//! `write_file` - write text content to a file.
//!
//! P2: file tools intercept writes/deletes so undo works across ANY path
//! (workspace or not). If the target already exists, the original is moved to
//! the trash and recorded for undo; a brand-new file is recorded as "created".

use crate::journal;
use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct WriteFileTool;

impl Tool for WriteFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write_file".into(),
            description: "Write text content to a file of any type. \
                Any text type is accepted (.txt, .md, .csv, .json, .xml, source code and more). \
                Creates it if missing, overwrites if present. Changes are tracked \
                and can be undone. Optional: `append:true` to add to the end, `encoding` = \"utf-8\" \
                (default) or \"gbk\". Prefer this over python for file writes."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["path", "content"],
                serde_json::json!({
                    "path": { "type": "string", "description": "Absolute or relative file path" },
                    "content": { "type": "string", "description": "Text content to write" },
                    "append": { "type": "boolean", "description": "Append to the end instead of overwriting (default false)" },
                    "encoding": { "type": "string", "enum": ["utf-8", "gbk"], "description": "Text encoding (default utf-8)" },
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
        // v3.0 R8-H4: writing THROUGH a symlink that leaves the workspace is a
        // write outside the workspace, whatever the path looks like.
        if !raw_path.is_empty() {
            // P1-40: resolve the target exactly like the write below (relative
            // to the SESSION workspace) and compare the symlink's real target
            // against that workspace — not against the process cwd, which for a
            // Finder-launched app is "/" and made escapes_root always None.
            let target = crate::sandbox::tool_path(&crate::journal::resolve_plans_path(raw_path));
            let is_link = target
                .symlink_metadata()
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            if is_link {
                let root = crate::sandbox::Policy::current().workspace().to_path_buf();
                if let Some(real) = crate::path_policy::escapes_root(&target, &root) {
                    anyhow::bail!(
                        "refused: {} is a symlink to {}, which is outside the workspace {}. Write to a path inside the workspace instead.",
                        target.display(),
                        real.display(),
                        root.display()
                    );
                }
            }
        }
        let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let append = args.get("append").and_then(|v| v.as_bool()).unwrap_or(false);
        let encoding = args.get("encoding").and_then(|v| v.as_str()).unwrap_or("utf-8");
        if raw_path.is_empty() {
            return Err(anyhow::anyhow!("write_file: missing 'path' argument"));
        }
        // v1.0.59: encode as requested (utf-8 default, gbk for legacy text files).
        let new_bytes: Vec<u8> = match encoding.to_ascii_lowercase().as_str() {
            "utf-8" | "utf8" => content.as_bytes().to_vec(),
            "gbk" | "gb2312" | "gb18030" => {
                let (cow, _, had_errors) = encoding_rs::GBK.encode(content);
                if had_errors {
                    return Err(anyhow::anyhow!("write_file: some characters cannot be encoded as GBK"));
                }
                cow.into_owned()
            }
            other => return Err(anyhow::anyhow!("write_file: unsupported encoding '{other}' (use utf-8 or gbk)")),
        };
        if crate::manual::is_manual_path(raw_path) {
            return Err(anyhow::anyhow!("write_file: /manual is the built-in read-only manual; it cannot be written."));
        }
        // P22 fix: resolve relative "plans/xxx.md" to the data dir's plans folder.
        // v1.0.117 (M4): the capability gate judges the path the CALLER named.
        // `plans/...` is mapped into the data dir on purpose (agent bookkeeping),
        // so guarding the resolved target would reject the feature itself.
        let path = crate::sandbox::tool_path(&crate::journal::resolve_plans_path(raw_path));
        // P1-40: the write gate and the write itself must resolve relative paths
        // from the SAME base. Non-plans paths are judged as the resolved
        // workspace path; the `plans/` alias keeps its bookkeeping-path rule.
        let raw_norm = raw_path.replace('\\', "/");
        let is_plans_alias = raw_norm == "plans" || raw_norm.starts_with("plans/");
        if is_plans_alias {
            crate::sandbox::guard_write(std::path::Path::new(raw_path))?;
        } else {
            crate::sandbox::guard_write(&path)?;
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| anyhow::anyhow!("write_file: {e}"))?;
            }
        }

        let task = journal::current_task();
        // P23 task 2: fix the overwrite-vs-create distinction. `trash_path` moves
        // the existing file away, so we must snapshot `existed` BEFORE the move.
        // M4: backup/undo failures are surfaced as warnings, not silently
        // swallowed — a lost backup must never be invisible to the model.
        let mut warnings = Vec::new();
        let existed = path.exists();
        // v3.0.6 (D-03): a full-content write computed from a stale read is a
        // LOST UPDATE, and until now it was silent — two sessions editing one
        // file ended with whichever write landed last, no warning, and the
        // other session's work gone. edit_file and multi_edit have enforced this
        // compare-and-swap since P25; write_file, the tool that REPLACES the
        // whole file, did not.
        //
        // Checked BEFORE the file is moved to the trash, so a refusal leaves
        // nothing behind: no backup, no half-written target, no journal entry
        // for a change that never happened.
        //
        // Fail-open on purpose: a path this task never read has no baseline, and
        // inventing one would refuse writes that are perfectly correct.
        if existed {
            if let Some(baseline) = super::file_session::known_content(&path) {
                let current = std::fs::read(&path).map_err(|e| {
                    anyhow::anyhow!(
                        "write_file: cannot read {} to verify this write ({e})",
                        path.display()
                    )
                })?;
                if baseline != current {
                    return Err(anyhow::anyhow!(
                        "StaleContentError: {} changed outside this session since it was last read, \
                         so this full-file write would discard those changes. Nothing was written. \
                         Re-read it with read_file, merge your edit into what is there now, and write again.",
                        path.display()
                    ));
                }
            }
        }
        // v1.0.59: capture the original bytes for append BEFORE the trash move.
        // v1.0.62 (CA-008): NEVER treat a read failure as an empty original —
        // doing so moved the real file to trash and wrote only the new bytes,
        // silently losing the old content.
        let original_bytes = if append && existed {
            std::fs::read(&path).map_err(|e| {
                anyhow::anyhow!(
                    "write_file: append aborted: cannot read existing file {} ({e}); \
                     refusing to overwrite it with only the appended content",
                    path.display()
                )
            })?
        } else {
            Vec::new()
        };
        // T-P2-46: remember WHERE the pre-image went. It used to be moved into
        // the trash and forgotten, so a failed write left the target path empty:
        // the caller got an error AND lost the file.
        let mut trashed_to: Option<std::path::PathBuf> = None;
        if existed && !task.is_empty() {
            match journal::trash_path(&path, &task) {
                Some(trash) => {
                    trashed_to = Some(trash.clone());
                    if let Err(e) = journal::record_trash(&task, &path, &trash) {
                        warnings.push(format!("warning: backup moved but the undo list write failed: {e}"));
                    }
                }
                None => warnings.push(format!(
                    "warning: could not move the original file to trash (backup failed); the overwrite cannot be undone via undo: {}",
                    path.display()
                )),
            }
        }
        // Brand-new file → record as created (undo removes it).
        if !existed && !task.is_empty() {
            if let Err(e) = journal::record_created(&task, &path) {
                warnings.push(format!("warning: new-file undo list write failed: {e}"));
            }
        }

        let payload = if append && existed {
            let mut buf = original_bytes;
            buf.extend_from_slice(&new_bytes);
            buf
        } else {
            new_bytes
        };
        // v1.0.72 (audit P0-5): write through a sibling temp file + rename so a
        // crash mid-write can never leave a truncated file behind (the journal
        // has already recorded the change as undoable, so a half-written file
        // would also desync the undo snapshot). Symlinks keep the old path:
        // renaming over a link replaces the link, not the file it points at.
        let write_res = if crate::util::is_symlink(&path) {
            std::fs::write(&path, &payload)
        } else {
            crate::util::write_atomic(&path, &payload)
        };
        if let Err(e) = write_res {
            // T-P2-46: put the original back before reporting. An error that also
            // discards the file is the worst outcome a write tool can produce.
            let note = match &trashed_to {
                Some(trash) => match std::fs::rename(trash, &path) {
                    Ok(()) => " The original was restored from the trash.".to_string(),
                    Err(re) => format!(
                        " The original is still in the trash at {} (restore failed: {re}).",
                        trash.display()
                    ),
                },
                None => String::new(),
            };
            return Err(anyhow::anyhow!("write_file: {e}.{note}"));
        }
        // P25 task 2: the agent's own write updates the CAS baseline so a
        // subsequent edit_file does not false-trigger "file changed".
        super::file_session::record_write(&path, &payload);
        let mut out = format!(
            "wrote {} bytes to {} ({})",
            payload.len(),
            path.display(),
            if append { "appended" } else { "full" }
        );
        if !warnings.is_empty() {
            out.push('\n');
            out.push_str(&warnings.join("\n"));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_requires_path_and_content() {
        let t = WriteFileTool;
        let spec = t.spec();
        assert_eq!(spec.name, "write_file");
        assert!(spec.parameters["required"].as_array().unwrap().contains(&serde_json::json!("path")));
        assert!(spec.parameters["required"].as_array().unwrap().contains(&serde_json::json!("content")));
    }

    #[test]
    fn writes_new_file() {
        let dir = std::env::temp_dir().join(format!("close_write_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("t.txt");
        let r = WriteFileTool.run(serde_json::json!({"path": f.to_string_lossy(), "content": "hello"})).unwrap();
        assert!(r.contains("5 bytes"));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "hello");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_mode_adds_to_end() {
        let dir = std::env::temp_dir().join(format!("close_append_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("t.txt");
        std::fs::write(&f, "a").unwrap();
        let r = WriteFileTool.run(serde_json::json!({"path": f.to_string_lossy(), "content": "b", "append": true})).unwrap();
        assert!(r.contains("appended"), "{r}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "ab");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_read_failure_aborts_without_losing_content() {
        // CA-008: an unreadable "existing" target must abort BEFORE the trash
        // move, never write empty+new over the old content.
        let dir = std::env::temp_dir().join(format!("close_append_fail_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("is_a_directory");
        std::fs::create_dir_all(&target).unwrap();
        let r = WriteFileTool.run(serde_json::json!({
            "path": target.to_string_lossy(),
            "content": "new",
            "append": true
        }));
        assert!(r.is_err(), "append to unreadable target must error");
        assert!(target.is_dir(), "the original target must not be moved/removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gbk_encoding_writes_gbk_bytes() {
        let dir = std::env::temp_dir().join(format!("close_gbk_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("t.csv");
        WriteFileTool.run(serde_json::json!({"path": f.to_string_lossy(), "content": "\u{4e2d}\u{6587}", "encoding": "gbk"})).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), vec![0xD6, 0xD0, 0xCE, 0xC4]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overwrite_moves_to_trash() {
        journal::set_current_task("write-test-task");
        let dir = std::env::temp_dir().join(format!("close_overwrite_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("t.txt");
        std::fs::write(&f, "original").unwrap();

        WriteFileTool.run(serde_json::json!({"path": f.to_string_lossy(), "content": "new"})).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "new");

        // The manifest must have a trash entry for the overwritten original.
        let m = journal::load_manifest("write-test-task").unwrap();
        assert!(!m.trashed.is_empty(), "overwrite should trash the original");
        journal::set_current_task("");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(journal::trash_dir("write-test-task"));
        let _ = std::fs::remove_dir_all(journal::journal_dir("write-test-task"));
    }
}
