//! present — declare existing files as final deliverables for the user,
//! mirroring reference packages/deliverables/tool-present.
//!
//! Only existing regular files are accepted, relative paths resolve against
//! the calling session's workspace, and a successful call is recorded in
//! close_core::deliverables (persisted by the GUI listener, displayed by the
//! web UI and the CLI/TUI).

use crate::deliverables::{self, DeliverableFile, DeliverableRecord};
use crate::tool::{object_schema, str_param, Tool, ToolArgs, ToolOutput, ToolSpec};
use serde_json::Value;

/// Per-call ceiling (reference default maxFiles: 8; prompt guidance recommends 1-2).
pub const MAX_FILES: usize = 8;

pub struct PresentTool;

impl Tool for PresentTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "present".into(),
            description: "Return existing files as final deliverables for the user. Call it once files are final; use it for separate files such as Office documents, spreadsheets and slide decks. The user opens the current files; contents are not copied.".into(),
            parameters: object_schema(
                vec!["files"],
                serde_json::json!({
                    "files": {
                        "type": "array",
                        "description": "Usually the 1-2 most important deliverables; at most 4 per call (8 enforced).",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["path"],
                            "properties": {
                                "path": str_param("Path of an existing regular file. Relative paths use the Session working directory."),
                                "description": str_param("Brief description for the user.")
                            }
                        }
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let files = args
            .get("files")
            .and_then(|v| v.as_array())
            .ok_or_else(|| anyhow::anyhow!("present: missing required parameter 'files' (an array of {{path, description?}})"))?;
        if files.is_empty() || files.len() > MAX_FILES {
            return Err(anyhow::anyhow!(
                "present: 'files' must contain 1 to {MAX_FILES} files (got {})",
                files.len()
            ));
        }
        let ctx = crate::tool_ctx::current_or_default();
        let base = ctx.cwd.clone();
        let mut resolved: Vec<DeliverableFile> = Vec::new();
        for (idx, entry) in files.iter().enumerate() {
            let Some(obj) = entry.as_object() else {
                return Err(anyhow::anyhow!(
                    "present: files[{idx}] must be an object with a 'path' field"
                ));
            };
            let raw_path = obj
                .get("path")
                .and_then(|v| v.as_str())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!("present: files[{idx}] requires a non-empty 'path'")
                })?;
            let description = obj
                .get("description")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let candidate = {
                let p = std::path::Path::new(raw_path);
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    base.join(p)
                }
            };
            // lstat first: a symlink/directory is not a presentable regular file.
            let meta = match std::fs::symlink_metadata(&candidate) {
                Ok(m) => m,
                Err(_) => {
                    return Err(anyhow::anyhow!(
                        "present: Cannot present {raw_path}: file not found. Check the path, create the file if needed, and retry."
                    ));
                }
            };
            if !meta.is_file() {
                return Err(anyhow::anyhow!(
                    "present: Cannot present {raw_path}: not a regular file"
                ));
            }
            // Refuse credential paths (same policy as read/edit tools).
            if crate::path_policy::is_refused(&candidate) {
                return Err(anyhow::anyhow!(
                    "present: Cannot present {raw_path}: refused by path policy"
                ));
            }
            let canonical = std::fs::canonicalize(&candidate).map_err(|e| {
                anyhow::anyhow!("present: Cannot present {raw_path}: {e}")
            })?;
            let size = std::fs::metadata(&canonical).map(|m| m.len()).unwrap_or(0);
            resolved.push(DeliverableFile {
                path: canonical.to_string_lossy().to_string(),
                description,
                bytes: size,
            });
        }
        let session_id = if !ctx.session_id.trim().is_empty() {
            ctx.session_id.clone()
        } else if !ctx.owner_id.trim().is_empty() && ctx.owner_id != "default" {
            ctx.owner_id.clone()
        } else {
            return Err(anyhow::anyhow!(
                "present requires an agent Session (no session id in the tool execution context)"
            ));
        };
        let record = DeliverableRecord {
            session_id,
            turn: ctx.turn,
            call_id: ctx.call_id.clone(),
            created_at: chrono::Utc::now().to_rfc3339(),
            files: resolved.clone(),
        };
        deliverables::record(record);
        let lines: Vec<String> = resolved
            .iter()
            .map(|f| format!("Presented {}", f.path))
            .collect();
        Ok(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_ctx::ToolExecCtx;
    use serde_json::json;
    use std::sync::Mutex;

    static LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn present_validates_and_records_regular_files() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        deliverables::clear();
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("report.txt");
        std::fs::write(&file, "hello").expect("write");
        let ctx = ToolExecCtx {
            owner_id: "s1".into(),
            session_id: "s1".into(),
            cwd: dir.path().to_path_buf(),
            call_id: "call-9".into(),
            turn: 2,
            ..Default::default()
        };
        let out = crate::tool_ctx::with_ctx(ctx, || {
            PresentTool.run(json!({"files":[{"path":"report.txt","description":"final report"}]}))
        })
        .expect("present succeeds");
        assert!(out.contains("Presented "), "{out}");
        let records = deliverables::list_for_session("s1");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].turn, 2);
        assert_eq!(records[0].call_id, "call-9");
        assert_eq!(records[0].files.len(), 1);
        assert_eq!(records[0].files[0].description.as_deref(), Some("final report"));
        assert_eq!(records[0].files[0].bytes, 5);

        // missing file
        let ctx2 = ToolExecCtx {
            owner_id: "s1".into(),
            session_id: "s1".into(),
            cwd: dir.path().to_path_buf(),
            ..Default::default()
        };
        let err = crate::tool_ctx::with_ctx(ctx2, || {
            PresentTool.run(json!({"files":[{"path":"nope.txt"}]}))
        })
        .expect_err("missing file refused");
        assert!(format!("{err}").contains("nope.txt"), "{err}");

        // directory is not a regular file
        let ctx3 = ToolExecCtx {
            owner_id: "s1".into(),
            session_id: "s1".into(),
            cwd: dir.path().to_path_buf(),
            ..Default::default()
        };
        let err = crate::tool_ctx::with_ctx(ctx3, || {
            PresentTool.run(json!({"files":[{"path":"."}]}))
        })
        .expect_err("directory refused");
        assert!(format!("{err}").contains("not a regular file"), "{err}");

        // empty list / too many
        let ctx4 = ToolExecCtx {
            session_id: "s1".into(),
            cwd: dir.path().to_path_buf(),
            ..Default::default()
        };
        let err = crate::tool_ctx::with_ctx(ctx4, || PresentTool.run(json!({"files":[]})))
            .expect_err("empty refused");
        assert!(format!("{err}").contains("files"), "{err}");
    }
}
