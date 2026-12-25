//! `delete_file` - move a file/folder to the trash (never a hard delete).
//!
//! P2: deletes are intercepted and the target is moved into the app-data trash
//! so undo can restore it across ANY path.

use crate::journal;
use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct DeleteFileTool;

impl Tool for DeleteFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "delete_file".into(),
            description: "Delete a file or empty folder. The item is moved to the trash \
                (NOT permanently deleted) and can be undone. Prefer this over python for deletes."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["path"],
                serde_json::json!({
                    "path": { "type": "string", "description": "Absolute or relative file/folder path" },
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
        if raw_path.is_empty() {
            return Err(anyhow::anyhow!("delete_file: missing 'path' argument"));
        }
        if crate::manual::is_manual_path(raw_path) {
            return Err(anyhow::anyhow!("delete_file: /manual is the built-in read-only manual; it cannot be deleted."));
        }
        let path = crate::sandbox::tool_path(std::path::Path::new(raw_path));
        crate::sandbox::guard_write(&path)?;
        if !path.exists() {
            return Err(anyhow::anyhow!("delete_file: path not found: {raw_path}"));
        }

        // T-P2-40: the tool promised "a file or EMPTY folder" and checked
        // neither. A directory argument moved a whole subtree — including the
        // workspace root — to the trash on the strength of one call, and the
        // only thing standing in the way was the approval card.
        if path.is_dir() {
            let mut entries = std::fs::read_dir(&path).map_err(|e| {
                anyhow::anyhow!("delete_file: cannot read {}: {e}", path.display())
            })?;
            if entries.next().is_some() {
                return Err(anyhow::anyhow!(
                    "delete_file: {} is a NON-EMPTY directory. This tool deletes one file or one EMPTY folder; moving a populated tree to the trash is not something a single call may do. Delete the files you mean, or use run_shell with the user's confirmation.",
                    path.display()
                ));
            }
            // ...and never the workspace root itself.
            let workspace = crate::sandbox::Policy::current().workspace().to_path_buf();
            if crate::path_policy::same_file(&path, &workspace) {
                return Err(anyhow::anyhow!(
                    "delete_file: {} is the workspace root. Refusing to move the project directory to the trash.",
                    path.display()
                ));
            }
        }

        let task = journal::current_task();
        // Use a synthetic bucket id when the delete happens outside an agent
        // task (e.g. spawn_agent sub-agent, or pre-task CLI calls). This keeps
        // the manifest coherent — every trash entry is recoverable from /api/changes.
        let bucket = if task.is_empty() { "untracked" } else { &task };
        let trash = journal::trash_path(&path, bucket)
            .ok_or_else(|| anyhow::anyhow!("delete_file: failed to move to trash"))?;
        // Always record the manifest entry, even for untracked deletes, so the
        // audit trail and undo surface can find the trashed item. The record
        // function is a no-op for empty task ids; we now pass the bucket id
        // instead so the entry is persisted under the untracked namespace.
        //
        // T-P2-41: the result of that record was dropped with `let _ =`, so a
        // failed write left an item in the trash that the undo manifest does not
        // know about — the one surface the user is told to trust. The item IS
        // already moved at this point, so the honest answer is a success that
        // says the undo entry could not be written and names both paths.
        match journal::record_trash(bucket, &path, &trash) {
            Ok(()) => Ok(format!(
                "moved to trash: {} -> {}",
                path.display(),
                trash.display()
            )),
            Err(e) => Ok(format!(
                "moved to trash: {} -> {}\nWARNING: the item IS in the trash, but recording it in the undo manifest failed ({e}). Undo may not list it — restore it from {} by hand if you need it back.",
                path.display(),
                trash.display(),
                trash.display()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_requires_path() {
        let t = DeleteFileTool;
        assert_eq!(t.spec().name, "delete_file");
        assert!(t.spec().parameters["required"].as_array().unwrap().contains(&serde_json::json!("path")));
    }

    /// T-P2-40: the tool promised "a file or empty folder" and checked neither.
    #[test]
    fn a_non_empty_directory_is_refused() {
        let dir = std::env::temp_dir().join(format!("close_del_dir_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("keeper.txt"), "data").unwrap();
        let err = DeleteFileTool
            .run(serde_json::json!({"path": dir.to_string_lossy()}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("NON-EMPTY directory"), "{err}");
        assert!(dir.join("keeper.txt").exists(), "nothing may move");
        // An EMPTY directory is still allowed (the documented contract).
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let out = DeleteFileTool
            .run(serde_json::json!({"path": empty.to_string_lossy()}))
            .unwrap();
        assert!(out.contains("moved to trash"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_moves_to_trash_and_records() {
        journal::set_current_task("del-test-task");
        let dir = std::env::temp_dir().join(format!("close_del_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("victim.txt");
        std::fs::write(&f, "data").unwrap();

        let r = DeleteFileTool.run(serde_json::json!({"path": f.to_string_lossy()})).unwrap();
        assert!(r.contains("trash"), "should report trash: {r}");
        assert!(!f.exists(), "original gone after delete");

        let m = journal::load_manifest("del-test-task").unwrap();
        assert!(!m.trashed.is_empty(), "manifest should record trash");
        journal::set_current_task("");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(journal::trash_dir("del-test-task"));
        let _ = std::fs::remove_dir_all(journal::journal_dir("del-test-task"));
    }
}
