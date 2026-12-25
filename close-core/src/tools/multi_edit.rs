//! `multi_edit` — v1.0.104: several exact-string edits on ONE file in a single
//! call, applied atomically.
//!
//! Why it exists: a refactor that touches five places in a file used to cost
//! five `edit_file` round trips (five model requests, five tool results, five
//! copies of the diff preview). `multi_edit` reads the file once, applies every
//! edit in order, and writes once — so the same change costs one request.
//!
//! Safety is identical to `edit_file`, and deliberately so:
//! * read-before-write is enforced (`file_session::was_read`);
//! * compare-and-swap against the last content the model saw (StaleContentError)
//!   so an external change can never be silently overwritten;
//! * UTF-8 is enforced, BOM and CRLF are preserved;
//! * every `old` must be UNIQUE in the CURRENT text unless `replace_all` is set,
//!   which is what stops an ambiguous edit from hitting the wrong occurrence;
//! * ALL-OR-NOTHING: if any edit fails to apply, nothing is written at all.
//!   A partially applied refactor is worse than a rejected one.
//!
//! The write is journaled by the agent loop (`is_side_effecting`), so one-click
//! undo still restores the file.

use std::path::PathBuf;

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct MultiEditTool;

impl Tool for MultiEditTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "multi_edit".into(),
            description: "Apply several exact-string edits to ONE file in a single call, \
                all-or-nothing. Read the file first (read_file). Each `old` must be unique in the \
                current text, or pass replace_all. Cheaper than calling edit_file once per hunk."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["path", "edits"],
                serde_json::json!({
                    "path": { "type": "string", "description": "File path" },
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "description": "Edits applied in order",
                        "items": {
                            "type": "object",
                            "properties": {
                                "old": { "type": "string", "description": "Exact text to find" },
                                "new": { "type": "string", "description": "Replacement text" },
                                "replace_all": { "type": "boolean", "description": "Replace every occurrence (default false)" }
                            },
                            "required": ["old", "new"]
                        }
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
        if path.is_empty() {
            return Err(anyhow::anyhow!("multi_edit: missing 'path'"));
        }
        if crate::manual::is_manual_path(path) {
            return Err(anyhow::anyhow!(
                "multi_edit: /manual is the built-in read-only manual; it cannot be written."
            ));
        }
        let edits = args
            .get("edits")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if edits.is_empty() {
            return Err(anyhow::anyhow!("multi_edit: 'edits' must be a non-empty array"));
        }

        let p = crate::sandbox::tool_path(std::path::Path::new(path));
        crate::sandbox::guard_write(&p)?;
        let canonical = p
            .canonicalize()
            .map_err(|_| anyhow::anyhow!("multi_edit: path not found: {path}"))?;

        // v3.0.6 tool audit (T-P0-6), same rule as `edit_file`: the credential
        // file is refused before it is read, so neither the edit nor its reply
        // can carry a key out of `.env` / `id_rsa` / `*.pem`.
        if let Some(refusal) = super::credential_refusal(&canonical) {
            return Err(anyhow::anyhow!(refusal));
        }

        if !super::file_session::was_read(&canonical) {
            return Err(anyhow::anyhow!(
                "multi_edit: read this file first (read_file) to understand the context before editing."
            ));
        }

        let current = std::fs::read(&canonical)
            .map_err(|e| anyhow::anyhow!("multi_edit: read failed: {e}"))?;
        match super::file_session::known_content(&canonical) {
            Some(baseline) if baseline != current => {
                return Err(anyhow::anyhow!(
                    "StaleContentError: the file was modified externally since the last read. \
                     Re-read it with read_file to confirm the current content before editing."
                ));
            }
            Some(_) => {}
            None => super::file_session::record_write(&canonical, &current),
        }

        let has_bom = current.starts_with(&[0xEF, 0xBB, 0xBF]);
        let body: &[u8] = if has_bom { &current[3..] } else { &current[..] };
        let content = match std::str::from_utf8(body) {
            Ok(s) => s.to_string(),
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "[Edit Refused] {} is not valid UTF-8 (first bad byte at offset {}). \
                     Nothing was written.",
                    canonical.display(),
                    e.valid_up_to()
                ));
            }
        };
        let has_crlf = content.contains("\r\n");
        // v3.0.8: the same gate edit_file has (T-P2-44). `has_crlf` decides the
        // ending for the WHOLE file on write, so a file that used CRLF in one
        // place and LF elsewhere came back uniformly CRLF: every untouched line
        // changed bytes and a one-line edit produced a whole-file diff. A mixed
        // file is refused instead — normalising it is the user's decision, not
        // a side effect of replacing one string.
        let crlf_lines = content.matches("\r\n").count();
        let lf_lines = content.matches('\n').count().saturating_sub(crlf_lines);
        if crlf_lines > 0 && lf_lines > 0 {
            return Err(anyhow::anyhow!(
                "[Edit Refused] {} mixes CRLF and LF line endings ({crlf_lines} CRLF, {lf_lines} LF). \
                 Rewriting it would normalise the entire file and change lines you did not touch. \
                 Nothing was written. Every file tool refuses this: a rewrite would have to \
                 pick one ending for the whole file. Normalise the endings first, then edit.",
                canonical.display()
            ));
        }
        let mut work = content.replace("\r\n", "\n");

        let mut applied: Vec<String> = Vec::new();
        for (i, e) in edits.iter().enumerate() {
            let old_raw = e.get("old").and_then(|v| v.as_str()).unwrap_or("");
            let new_raw = e.get("new").and_then(|v| v.as_str()).unwrap_or("");
            let replace_all = e
                .get("replace_all")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if old_raw.is_empty() {
                return Err(anyhow::anyhow!(
                    "[Edit Refused] edits[{i}].old is empty; nothing was written."
                ));
            }
            let old = old_raw.replace("\r\n", "\n");
            let new = new_raw.replace("\r\n", "\n");
            let n = work.matches(&old).count();
            if n == 0 {
                return Err(anyhow::anyhow!(
                    "[Edit Failed] edits[{i}].old was not found in the file after applying the \
                     earlier edits. Nothing was written. Re-read the file to see its current \
                     content (an earlier edit may have changed the text you match on)."
                ));
            }
            if n > 1 && !replace_all {
                return Err(anyhow::anyhow!(
                    "[Edit Ambiguous] edits[{i}].old matched {n} places. Add surrounding context, \
                     or set replace_all on that edit. Nothing was written."
                ));
            }
            work = if replace_all {
                work.replace(&old, &new)
            } else {
                work.replacen(&old, &new, 1)
            };
            applied.push(if replace_all {
                format!("edits[{i}]: {n} occurrence(s)")
            } else {
                format!("edits[{i}]: 1 occurrence")
            });
        }

        // T-P2-45: the module doc promises "safety is identical to edit_file",
        // but edit_file refuses a change that does not parse and this tool did
        // not — a multi-edit could leave a syntactically broken file and report
        // success. Same gate, before the write (so there is never a broken tree
        // to roll back).
        if let Err(issue) = crate::verify::check_text(&canonical, &work) {
            return Err(anyhow::anyhow!(
                "[Edit Syntax Invalid] {issue}. The file was NOT modified."
            ));
        }
        let mut out: Vec<u8> = if has_crlf {
            work.replace('\n', "\r\n").into_bytes()
        } else {
            work.into_bytes()
        };
        if has_bom {
            let mut with_bom = vec![0xEF, 0xBB, 0xBF];
            with_bom.append(&mut out);
            out = with_bom;
        }

        let write_res = if crate::util::is_symlink(&canonical) {
            std::fs::write(&canonical, &out)
        } else {
            crate::util::write_atomic(&canonical, &out)
        };
        write_res.map_err(|e| anyhow::anyhow!("multi_edit: write failed: {e}"))?;
        super::file_session::record_write(&canonical, &out);

        Ok(format!(
            "edited: {}\n{}\nbytes: {} → {}",
            canonical.display(),
            applied.join("\n"),
            current.len(),
            out.len()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("close_multi_edit_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read(path: &PathBuf) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    fn mark(path: &PathBuf, bytes: &[u8]) {
        super::super::file_session::mark_read(path, bytes);
    }

    fn setup(tag: &str, body: &str) -> PathBuf {
        let dir = workspace(tag);
        let f = dir.join("a.txt");
        std::fs::write(&f, body).unwrap();
        mark(&f.canonicalize().unwrap(), body.as_bytes());
        f
    }

    #[test]
    fn applies_every_edit_and_writes_once() {
        let f = setup("ok", "alpha beta\ngamma delta\n");
        let out = MultiEditTool
            .run(serde_json::json!({
                "path": f.to_string_lossy(),
                "edits": [
                    { "old": "alpha", "new": "ALPHA" },
                    { "old": "delta", "new": "DELTA" }
                ]
            }))
            .unwrap();
        assert!(out.contains("edits[0]") && out.contains("edits[1]"), "{out}");
        assert_eq!(read(&f), "ALPHA beta\ngamma DELTA\n");
    }

    #[test]
    fn a_failing_edit_writes_nothing_at_all() {
        let f = setup("atomic", "one\ntwo\n");
        let err = MultiEditTool
            .run(serde_json::json!({
                "path": f.to_string_lossy(),
                "edits": [
                    { "old": "one", "new": "ONE" },
                    { "old": "does-not-exist", "new": "x" }
                ]
            }))
            .unwrap_err()
            .to_string();
        assert!(err.contains("was not found"), "{err}");
        assert_eq!(read(&f), "one\ntwo\n", "a partial refactor must never be written");
    }

    #[test]
    fn ambiguous_match_is_rejected_unless_replace_all() {
        let f = setup("ambig", "x\nx\n");
        let err = MultiEditTool
            .run(serde_json::json!({
                "path": f.to_string_lossy(),
                "edits": [{ "old": "x", "new": "y" }]
            }))
            .unwrap_err()
            .to_string();
        assert!(err.contains("matched 2 places"), "{err}");
        assert_eq!(read(&f), "x\nx\n");

        MultiEditTool
            .run(serde_json::json!({
                "path": f.to_string_lossy(),
                "edits": [{ "old": "x", "new": "y", "replace_all": true }]
            }))
            .unwrap();
        assert_eq!(read(&f), "y\ny\n");
    }

    #[test]
    fn crlf_and_bom_survive() {
        let dir = workspace("crlf");
        let f = dir.join("b.txt");
        std::fs::write(&f, b"\xEF\xBB\xBFone\r\ntwo\r\n").unwrap();
        mark(&f.canonicalize().unwrap(), b"\xEF\xBB\xBFone\r\ntwo\r\n");
        MultiEditTool
            .run(serde_json::json!({
                "path": f.to_string_lossy(),
                "edits": [{ "old": "two", "new": "TWO" }]
            }))
            .unwrap();
        let bytes = std::fs::read(&f).unwrap();
        assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]), "BOM must be preserved");
        assert!(String::from_utf8_lossy(&bytes).contains("one\r\nTWO\r\n"), "CRLF must be preserved");
    }

    /// v3.0.8: a file that MIXES CRLF and LF is refused, exactly as edit_file
    /// refuses it. Rewriting it would re-end every untouched line and turn a
    /// one-line edit into a whole-file diff — a silent rewrite of bytes the
    /// caller never asked to change.
    #[test]
    fn a_mixed_line_ending_file_is_refused_not_re_normalised() {
        let body = "one\r\ntwo\nthree\r\n";
        let f = setup("mixed", body);
        let err = MultiEditTool
            .run(serde_json::json!({
                "path": f.to_string_lossy(),
                "edits": [{ "old": "two", "new": "TWO" }]
            }))
            .expect_err("a mixed-ending file must be refused, not normalised")
            .to_string();
        assert!(err.contains("CRLF") && err.contains("LF"), "must name both endings: {err}");
        assert_eq!(
            std::fs::read(&f).unwrap(),
            body.as_bytes(),
            "nothing may be written when the edit is refused"
        );
    }

    #[test]
    fn refuses_an_unread_file() {
        let dir = workspace("unread");
        let f = dir.join("c.txt");
        std::fs::write(&f, "hello\n").unwrap();
        let err = MultiEditTool
            .run(serde_json::json!({
                "path": f.to_string_lossy(),
                "edits": [{ "old": "hello", "new": "bye" }]
            }))
            .unwrap_err()
            .to_string();
        assert!(err.contains("read this file first"), "{err}");
    }

    /// T-P2-45: the doc promises the same safety as edit_file, which refuses a
    /// change that does not parse. multi_edit did not.
    #[test]
    fn a_change_that_breaks_the_syntax_is_refused() {
        let dir = workspace("syntax");
        let f = dir.join("lib.rs");
        std::fs::write(&f, "pub fn ok() {}\n").unwrap();
        mark(&f.canonicalize().unwrap(), b"pub fn ok() {}\n");
        let err = MultiEditTool
            .run(serde_json::json!({
                "path": f.to_string_lossy(),
                "edits": [{ "old": "pub fn ok() {}", "new": "pub fn ok( {" }]
            }))
            .unwrap_err()
            .to_string();
        assert!(err.contains("Edit Syntax Invalid"), "{err}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "pub fn ok() {}\n", "nothing was written");
    }

    /// T-P0-6, the multi_edit half: the same credential refusal as `edit_file`,
    /// raised before the file is read so no key can appear in the reply.
    #[test]
    fn a_credential_file_is_refused_and_no_key_is_echoed() {
        let dir = workspace("cred");
        let f = dir.join(".env");
        let secret = "OPENAI_API_KEY=sk-live-SENTINEL\n";
        std::fs::write(&f, secret).unwrap();
        let canon = f.canonicalize().unwrap();
        mark(&canon, secret.as_bytes());
        let err = MultiEditTool
            .run(serde_json::json!({
                "path": f.to_string_lossy(),
                "edits": [{ "old": "sk-live-SENTINEL", "new": "redacted" }]
            }))
            .unwrap_err()
            .to_string();
        assert!(err.contains("Edit Refused"), "{err}");
        assert!(err.contains("credential file"), "{err}");
        assert!(!err.contains("sk-live-SENTINEL"), "the refusal must not echo the key: {err}");
        assert_eq!(std::fs::read_to_string(&canon).unwrap(), secret, "the file must be untouched");
    }
}
