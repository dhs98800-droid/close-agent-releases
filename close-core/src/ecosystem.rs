//! Ecosystem tools: external sub-agents, forked sub-agents and Office document tools.
//!
//! These are registered on the shared tool surface (GUI, CLI, TUI) by
//! close-gui::tool_surface / close_cli without changing the fixed built-in
//! table, the same way recall, bridge tools and MCP tools are added.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::tool::{object_schema, str_param, FnTool, ToolRegistry, ToolSpec};

use crate::{external_agent, office};

fn office_out_dir() -> PathBuf {
    crate::journal::data_root().join("office-out")
}

fn read_input(path: &str) -> anyhow::Result<Vec<u8>> {
    let p = PathBuf::from(path);
    let meta = std::fs::metadata(&p).map_err(|e| anyhow::anyhow!("cannot read {path}: {e}"))?;
    if meta.len() > 64 * 1024 * 1024 {
        anyhow::bail!("input document exceeds the 64 MiB limit");
    }
    std::fs::read(&p).map_err(|e| anyhow::anyhow!("cannot read {path}: {e}"))
}

fn resolve_input(path: &str) -> PathBuf {
    let p = PathBuf::from(path);
    if p.is_absolute() {
        p
    } else {
        crate::tools::use_skill::current_workspace().join(p)
    }
}

/// The five ecosystem tools registered on the shared surface.
pub fn ecosystem_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "fork_agent".into(),
            description: "Fork an in-process child agent that inherits the parent conversation brief. It completes one self-contained task and returns the child's summary.".into(),
            parameters: object_schema(
                vec!["task"],
                json!({
                    "task": str_param("The task for the forked child agent")
                }),
            ),
        },
        ToolSpec {
            name: "delegate_external_agent".into(),
            description: "Delegate a task to an external sub-agent provider: stream-json, app-server, acp or agent-sdk. Spawns the real provider CLI/protocol, applies scrubbed environment and timeout, and returns the strict final output or a fixed safe failure diagnostic.".into(),
            parameters: object_schema(
                vec!["provider", "task"],
                json!({
                    "provider": { "type": "string", "enum": ["stream-json", "app-server", "acp", "agent-sdk"], "description": "External sub-agent provider" },
                    "task": str_param("The task/prompt for the external agent"),
                    "model": str_param("Optional model id passed to the provider"),
                    "cwd": str_param("Optional working directory (defaults to the workspace)"),
                    "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 3600, "description": "Wall-clock timeout in seconds (default 600)" },
                    "permission_mode": str_param("Optional provider permission mode (e.g. dontAsk for stream-json, never for app-server)"),
                    "permission_policy": { "type": "string", "enum": ["allow", "reject"], "description": "ACP permission request policy (default reject)" },
                    "profile": str_param("Optional agent-sdk profile name")
                }),
            ),
        },
        ToolSpec {
            name: "document_convert".into(),
            description: "Convert an Office document (doc, docx, odt, txt, md, xls, xlsx, ods, csv, ppt, pptx, odp). Word: pdf, docx, odt, txt, md, html. Excel: pdf, xlsx, ods, csv, md, json. PowerPoint: pdf, pptx, odp, txt, md. The input is never modified; the output is saved in the app's office-out directory and its absolute path returned.".into(),
            parameters: object_schema(
                vec!["input", "format"],
                json!({
                    "input": str_param("Path to the input document (absolute or workspace-relative)"),
                    "format": { "type": "string", "enum": office::OUTPUT_FORMATS, "description": "Target output format" },
                    "output": str_param("Optional explicit output path (must differ from the input)")
                }),
            ),
        },
        ToolSpec {
            name: "document_render".into(),
            description: "Render preview pages of an Office file or PDF. Returns HTML/text pages, page count and renderer. Spreadsheets select sheet (and optional A1 range) instead of pages; pages are distinct one-based numbers; dpi is 24..600.".into(),
            parameters: object_schema(
                vec!["input"],
                json!({
                    "input": str_param("Path to doc, docx, odt, xls, xlsx, ods, ppt, pptx, odp, or pdf"),
                    "pages": { "type": "array", "items": { "type": "integer" }, "description": "Distinct one-based pages or slides; omit for all" },
                    "sheet": str_param("Exact worksheet name; spreadsheet inputs only"),
                    "range": str_param("A1 range such as A1:H40; requires sheet"),
                    "dpi": { "type": "integer", "minimum": 24, "maximum": 600, "description": "Preview resolution hint" },
                    "renderer": { "type": "string", "enum": ["libreoffice", "poppler", "close-preview"], "description": "Render backend; omit for the built-in preview" }
                }),
            ),
        },
        ToolSpec {
            name: "document_recalculate".into(),
            description: "Recalculate a spreadsheet workbook (xls, xlsx, ods) and save it as xlsx or ods in the app's office-out directory. The input is never modified.".into(),
            parameters: object_schema(
                vec!["input", "format"],
                json!({
                    "input": str_param("Path to an xls, xlsx, or ods workbook"),
                    "format": { "type": "string", "enum": office::RECALCULATION_FORMATS, "description": "Output workbook format" }
                }),
            ),
        },
    ]
}

/// Register the ecosystem tools into a shared tool registry.
pub fn register_ecosystem_tools(registry: &ToolRegistry) {
    let specs = ecosystem_specs();

    let fork_spec = specs[0].clone();
    registry.register(FnTool::new(fork_spec, |args| {
        let task = args
            .get("task")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| anyhow::anyhow!("fork_agent: 'task' is required"))?
            .to_string();
        let brief = crate::tools::spawn_agent::current_parent_brief();
        let task_id = uuid::Uuid::new_v4().to_string();
        let child = task.clone();
        let output = std::thread::spawn(move || {
            crate::tools::spawn_agent::run_fork_child(&child, &brief, task_id)
        })
        .join()
        .map_err(|_| anyhow::anyhow!("forked child panicked"))??;
        Ok(json!({
            "provider": "fork",
            "inherited_parent_context": !crate::tools::spawn_agent::current_parent_brief().is_empty(),
            "output": output
        })
        .to_string())
    }));

    let ext_spec = specs[1].clone();
    registry.register(FnTool::new(ext_spec, |args| {
        let provider_name = args
            .get("provider")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("delegate_external_agent: 'provider' is required"))?;
        let provider = external_agent::ExternalProvider::parse(provider_name)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "delegate_external_agent: unknown provider '{provider_name}' (expected stream-json, app-server, acp, agent-sdk)"
                )
            })?;
        let task = args
            .get("task")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| anyhow::anyhow!("delegate_external_agent: 'task' is required"))?;
        let cwd = args
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| crate::tools::use_skill::current_workspace().display().to_string());
        let policy = match args.get("permission_policy").and_then(Value::as_str) {
            Some("allow") => external_agent::PermissionPolicy::Allow,
            _ => external_agent::PermissionPolicy::Reject,
        };
        let timeout_secs = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(external_agent::DEFAULT_TIMEOUT_SECS)
            .clamp(1, 3600);
        let req = external_agent::ExternalAgentRequest {
            provider,
            prompt: task.to_string(),
            cwd,
            model: args.get("model").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
            permission_mode: args
                .get("permission_mode")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            permission_policy: policy,
            program: None,
            args: Vec::new(),
            env: Default::default(),
            timeout: Some(Duration::from_secs(timeout_secs)),
            profile: args.get("profile").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
        };
        let result = external_agent::run_external(&req);
        let body = serde_json::to_string(&result).unwrap_or_else(|_| "{}".into());
        if result.ok {
            Ok(body)
        } else {
            // A failed external run is a failed tool call carrying the fixed
            // safe diagnostic (never raw stderr or credentials).
            Err(anyhow::anyhow!("{}", result.error.unwrap_or_else(|| "external agent failed".into())))
        }
    }));

    let convert_spec = specs[2].clone();
    registry.register(FnTool::new(convert_spec, |args| {
        let input = args
            .get("input")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("document_convert: 'input' is required"))?;
        let format = args
            .get("format")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("document_convert: 'format' is required"))?;
        let path = resolve_input(input);
        let bytes = read_input(&path.to_string_lossy())?;
        let (out, info) = office::convert_bytes(&path.to_string_lossy(), &bytes, format)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let out_path = match args.get("output").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
            Some(o) => resolve_input(o),
            None => office_out_dir().join(format!(
                "{}-{}.{}",
                uuid::Uuid::new_v4(),
                path.file_stem().and_then(|s| s.to_str()).unwrap_or("document"),
                info.format
            )),
        };
        office::save_converted(&path, &out_path, &out).map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(json!({
            "operation": "convert",
            "path": path.canonicalize().unwrap_or(path.clone()).display().to_string(),
            "file": out_path.display().to_string(),
            "format": info.format,
            "bytes": info.bytes,
            "pageCount": info.page_count
        })
        .to_string())
    }));

    let render_spec = specs[3].clone();
    registry.register(FnTool::new(render_spec, |args| {
        let input = args
            .get("input")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("document_render: 'input' is required"))?;
        let render_args: office::RenderArgs = serde_json::from_value(args.clone())
            .map_err(|e| anyhow::anyhow!("document_render: invalid arguments: {e}"))?;
        let path = resolve_input(input);
        let bytes = read_input(&path.to_string_lossy())?;
        let result = office::render_document(&path.to_string_lossy(), &bytes, &render_args)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(serde_json::to_string(&result).unwrap_or_else(|_| "{}".into()))
    }));

    let recalc_spec = specs[4].clone();
    registry.register(FnTool::new(recalc_spec, |args| {
        let input = args
            .get("input")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("document_recalculate: 'input' is required"))?;
        let format = args
            .get("format")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("document_recalculate: 'format' is required"))?;
        let path = resolve_input(input);
        let bytes = read_input(&path.to_string_lossy())?;
        let (out, info) = office::recalculate_bytes(&path.to_string_lossy(), &bytes, format)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let out_path = office_out_dir().join(format!(
            "{}-{}.{}",
            uuid::Uuid::new_v4(),
            path.file_stem().and_then(|s| s.to_str()).unwrap_or("workbook"),
            info.format
        ));
        office::save_converted(&path, &out_path, &out).map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(json!({
            "operation": "recalculate",
            "path": path.canonicalize().unwrap_or(path.clone()).display().to_string(),
            "file": out_path.display().to_string(),
            "format": info.format,
            "bytes": info.bytes
        })
        .to_string())
    }));
}

/// The provider catalog is shared with CLI/GUI listings.
pub fn subagent_catalog_json() -> Value {
    json!(external_agent::catalog())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ecosystem_tools_register_with_expected_names_and_schemas() {
        let reg = ToolRegistry::new();
        register_ecosystem_tools(&reg);
        let names: Vec<String> = reg.specs_all().into_iter().map(|s| s.name).collect();
        for want in ["fork_agent", "delegate_external_agent", "document_convert", "document_render", "document_recalculate"] {
            assert!(names.contains(&want.to_string()), "missing {want}");
        }
        let convert = reg.specs_all().into_iter().find(|s| s.name == "document_convert").unwrap();
        assert_eq!(convert.parameters["required"], json!(["input", "format"]));
    }

    #[test]
    fn external_tool_rejects_unknown_provider_and_reports_fixed_failure() {
        let reg = ToolRegistry::new();
        register_ecosystem_tools(&reg);
        let bad = reg
            .execute("delegate_external_agent", json!({"provider": "nope", "task": "x"}), "c1")
            .unwrap();
        assert!(!bad.success);
        assert!(bad.output.contains("unknown provider"), "{}", bad.output);
        let missing = reg.execute("delegate_external_agent", json!({"provider": "stream-json", "task": "x"}), "c2").unwrap();
        // No stream-json CLI in CI: either a fixed safe failure or success if installed.
        if !missing.success {
            assert!(missing.output.contains("Product subagent failure"), "{}", missing.output);
        }
    }

    #[test]
    fn document_tools_convert_render_and_recalculate_end_to_end() {
        let dir = std::env::temp_dir().join(format!("close-ecosystem-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let csv = dir.join("data.csv");
        std::fs::write(&csv, "name,qty\napple,2\nbanana,5\n").unwrap();
        let reg = ToolRegistry::new();
        register_ecosystem_tools(&reg);
        let xlsx = dir.join("data.xlsx");
        let out = reg
            .execute(
                "document_convert",
                json!({"input": csv.display().to_string(), "format": "xlsx", "output": xlsx.display().to_string()}),
                "c1",
            )
            .unwrap();
        assert!(out.success, "{}", out.output);
        let v: Value = serde_json::from_str(&out.output).unwrap();
        assert_eq!(v["format"], "xlsx");
        let rendered = reg
            .execute("document_render", json!({"input": xlsx.display().to_string(), "sheet": "Sheet1"}), "c2")
            .unwrap();
        assert!(rendered.success, "{}", rendered.output);
        let rv: Value = serde_json::from_str(&rendered.output).unwrap();
        assert_eq!(rv["renderer"], "close-preview");
        assert!(rv["pages"][0]["text"].as_str().unwrap().contains("banana,5"));
        let recalc = reg
            .execute("document_recalculate", json!({"input": xlsx.display().to_string(), "format": "ods"}), "c3")
            .unwrap();
        assert!(recalc.success, "{}", recalc.output);
        // Validation failures surface as failed tool calls.
        let bad = reg
            .execute("document_render", json!({"input": xlsx.display().to_string(), "pages": [1]}), "c4")
            .unwrap();
        assert!(!bad.success);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
