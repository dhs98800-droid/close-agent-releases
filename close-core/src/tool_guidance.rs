//! v4.5.0: actionable guidance when a tool cannot do what the caller asked.
//!
//! A model that calls the wrong tool must learn the right one in the same
//! turn. The old failure text only said "not supported", and some hints named
//! tools the current run surface hides (GUI-only tools in the CLI). This
//! module is the single mapping from a failed call to a currently visible
//! alternative, appended at the ToolRegistry exit point for every built-in,
//! host and MCP tool.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

/// Whether the active model accepts audio/video input, which is what makes
/// `read_media` visible. Default false: a tool-only unit test must never be
/// told to call a capability-gated tool it cannot see.
static MEDIA_INPUT_ENABLED: AtomicBool = AtomicBool::new(false);

pub fn set_media_input_enabled(on: bool) {
    MEDIA_INPUT_ENABLED.store(on, Ordering::Relaxed);
}

pub fn media_input_enabled() -> bool {
    MEDIA_INPUT_ENABLED.load(Ordering::Relaxed)
}

/// Tool -> alternative tools, in preference order. Used for hidden tools and
/// as a general fallback; every target is filtered by [`visible_now`] before
/// it can reach the model.
pub const ALTERNATIVES: &[(&str, &[&str])] = &[
    ("read_file", &["read_media", "run_shell"]),
    ("read_media", &["read_file", "run_shell"]),
    ("list_dir", &["read_file", "run_shell"]),
    ("grep_files", &["list_dir", "read_file"]),
    ("find_symbol", &["grep_files", "list_dir"]),
    ("find_references", &["grep_files", "list_dir"]),
    ("apply_patch", &["read_file", "write_file"]),
    ("write_file", &["apply_patch", "read_file"]),
    ("edit_file", &["apply_patch", "read_file"]),
    ("multi_edit", &["apply_patch", "read_file"]),
    ("smart_apply", &["apply_patch", "read_file"]),
    ("smart_patch", &["apply_patch", "read_file"]),
    ("smart_read", &["read_file"]),
    ("smart_grep", &["grep_files"]),
    ("smart_context", &["read_file", "grep_files"]),
    ("smart_test", &["run_shell"]),
    ("glob_files", &["list_dir", "grep_files"]),
    ("directory_tree", &["list_dir"]),
    ("python_exec", &["run_shell", "calc", "json_query"]),
    ("cargo_exec", &["run_shell"]),
    ("git_status", &["run_shell"]),
    ("git_diff", &["run_shell"]),
    ("git_restore", &["run_shell"]),
    ("calc", &["run_shell"]),
    ("json_query", &["read_file", "run_shell"]),
    ("screenshot", &["read_file", "run_shell"]),
    ("show_image", &["read_file"]),
    ("present", &["write_file", "run_shell"]),
    ("generate_image", &["run_shell", "ask_user"]),
    ("workspace_open", &["ask_user", "run_shell"]),
    ("workspace_act", &["ask_user", "run_shell"]),
    ("workspace_read", &["run_shell", "ask_user"]),
    ("browser", &["run_shell", "fetch_page"]),
    ("fetch_page", &["web_search", "run_shell"]),
    ("web_search", &["fetch_page"]),
    ("document_read", &["read_file", "run_shell"]),
    ("document_create", &["write_file", "run_shell"]),
    ("document_convert", &["document_read", "run_shell"]),
    ("document_render", &["read_file", "run_shell"]),
    ("document_recalculate", &["run_shell"]),
    ("terminal_open", &["run_shell"]),
    ("terminal_send", &["terminal_list", "terminal_open"]),
    ("terminal_read", &["terminal_list", "terminal_open"]),
    ("terminal_signal", &["terminal_list", "terminal_close"]),
    ("terminal_close", &["terminal_list"]),
    ("terminal_list", &["run_shell"]),
    ("job_list", &["run_shell"]),
    ("job_output", &["job_list", "run_shell"]),
    ("job_kill", &["job_list"]),
    ("todo_write", &["view_task"]),
    ("use_skill", &["tool_help"]),
    ("spawn_agent", &["tool_help"]),
    ("ask_user", &["run_shell"]),
    ("run_code", &["run_shell", "tool_help"]),
    ("tool_help", &[]),
];

/// True when `name` is on the model-visible surface right now.
pub fn visible_now(name: &str) -> bool {
    if crate::tool_surface::hidden_now(name) {
        return false;
    }
    if name == "read_media" {
        return media_input_enabled();
    }
    if crate::tools::BUILTIN_TOOL_NAMES.contains(&name) {
        return crate::tools::MODEL_EXPOSED_TOOLS.contains(&name);
    }
    // Host-surface, MCP, plugin and runtime tools are visible unless the
    // surface gate hid them above.
    true
}


/// The visible fallback tools for `tool` (static table + visibility filter).
pub fn alternatives_for(tool: &str, extra: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for name in extra {
        if visible_now(name) && !out.iter().any(|n| n == name) {
            out.push((*name).to_string());
        }
    }
    if let Some((_, list)) = ALTERNATIVES.iter().find(|(from, _)| *from == tool) {
        for name in *list {
            if visible_now(name) && !out.iter().any(|n| n == name) {
                out.push((*name).to_string());
            }
        }
    }
    if out.is_empty() && visible_now("tool_help") {
        out.push("tool_help".to_string());
    }
    out
}

fn arg_path(args: &Value) -> Option<String> {
    for key in ["path", "file", "input", "target", "dir"] {
        if let Some(s) = args.get(key).and_then(|v| v.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn ext_of(path: &str) -> String {
    path.split(['?', '#'])
        .next()
        .unwrap_or(path)
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn is_raster_ext(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "avif")
}

fn is_media_ext(ext: &str) -> bool {
    matches!(
        ext,
        "mp3" | "wav" | "m4a" | "ogg" | "flac" | "aac" | "opus"
            | "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v"
    )
}

fn join_tools(names: &[String]) -> String {
    names
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(" / ")
}

/// Guidance appended to a failed tool result. `None` means the failure is
/// self-explanatory and no alternative applies.
pub fn guidance_for(tool: &str, args: &Value, error: &str) -> Option<String> {
    let err = error.to_ascii_lowercase();
    let path = arg_path(args);
    let ext = path.as_deref().map(ext_of).unwrap_or_default();

    // 1. A hidden/GUI-only tool is not on this run's surface: say so first.
    if crate::tool_surface::hidden_now(tool) {
        let alts = alternatives_for(tool, &[]);
        return Some(format!(
            "`{tool}` is not visible on this run's tool surface (GUI-only tool). Use {} instead, or call `tool_help` for the visible list.",
            join_tools(&alts)
        ));
    }

    // 2. read_file: wrong kind of file / directory.
    if tool == "read_file" {
        if err.contains("is a directory") || err.contains("directory (os error") {
            let alts = alternatives_for("list_dir", &["list_dir"]);
            return Some(format!(
                "`read_file` reads files only. Use {} on {} instead.",
                join_tools(&alts),
                path.as_deref().unwrap_or("that path")
            ));
        }
        if err.contains("audio/video") || is_media_ext(&ext) {
            if visible_now("read_media") {
                return Some("`read_file` cannot read audio/video as text. Use `read_media` (it is listed for this model) or `run_shell` (file, ffprobe/ffmpeg) for metadata.".to_string());
            }
            return Some("`read_file` cannot read audio/video as text, and no media reader is visible on this run's tool surface. Use `run_shell` (file, ffprobe/ffmpeg) for metadata and tell the user you cannot view the media.".to_string());
        }
        if err.contains("binary")
            || err.contains("not a recognised raster image")
            || err.contains("not a recognized raster image")
            || err.contains("unsupported image type")
            || err.contains("magic bytes")
        {
            if is_raster_ext(&ext) {
                if err.contains("magic") || err.contains("recognised raster") || err.contains("recognized raster") {
                    return Some(format!(
                        "That file is not a readable raster image (the bytes do not match the extension). Use `run_shell` (`file`, `sips -g pixelWidth -g pixelHeight`) to inspect it, or `read_file` with `binary=true` for base64; do not retry it as an image."
                    ));
                }
                return Some(format!(
                    "For a raster image call `read_file` with only `path` (no `binary=true`): raster images attach to your request as multimodal image content when vision is enabled, and the tool result states truthfully whether the image was attached. For pixel stats use `run_shell` (`sips -g`, `file`)."
                ));
            }
            if is_media_ext(&ext) {
                let alts = alternatives_for("read_media", &["read_media"]);
                if visible_now("read_media") {
                    return Some(format!(
                        "`read_file` cannot read audio/video as text. Use {} with this path (the result states what was attached), or `run_shell` (`ffprobe`/`ffmpeg`) for metadata.",
                        join_tools(&alts)
                    ));
                }
                return Some(format!(
                    "`read_file` cannot read audio/video as text, and `read_media` is not on your visible tool surface for this model (enable audio/video input on the active model to unlock it). Use `run_shell` (`ffprobe`/`ffmpeg`) for metadata, and tell the user you cannot view the media."
                ));
            }
            let alts = alternatives_for("run_shell", &["run_shell"]);
            return Some(format!(
                "`read_file` only returns text. For binary/archive/executable files use {} (for example `file`, `head -c`, `xxd`, `unzip -l`, `tar -tf`), or pass `binary=true` when you really need base64.",
                join_tools(&alts)
            ));
        }
    }

    // 3. list_dir on a file.
    if tool == "list_dir" && (err.contains("not found") || err.contains("cannot read directory") || err.contains("not a directory")) {
        if let Some(p) = path.as_deref() {
            if std::path::Path::new(p).is_file() {
                return Some(format!(
                    "`list_dir` lists directories only. Use `read_file` on `{p}`; if you meant a pattern lookup, use `grep_files` or `list_dir` on its parent directory."
                ));
            }
        }
        return Some(
            "Check the directory path with `list_dir` (omit `dir` for the current working directory) or use `run_shell` (`pwd`, `ls`) to locate it.".to_string(),
        );
    }

    // 4. read_media given a non-media file.
    if tool == "read_media" {
        let alts = alternatives_for("read_media", &["read_file"]);
        return Some(format!(
            "`read_media` handles local audio/video files only. For images, text, source code or documents use {} instead; for metadata use `run_shell` (`file`, `ffprobe`).",
            join_tools(&alts)
        ));
    }

    // 5. screenshot/show_image: attach vs display.
    if tool == "screenshot" {
        let alt = if visible_now("read_file") { "`read_file` on the image path" } else { "`run_shell`" };
        return Some(format!(
            "`screenshot` only attaches an existing image file - screen capture is disabled. Pass `path` of an existing image, or use {alt} to look at an image file."
        ));
    }
    if tool == "show_image" {
        return Some(
            "`show_image` only renders an image to the USER; it does not let you inspect it. To see an image yourself call `read_file` on its path (when vision is enabled the result says whether it was attached).".to_string(),
        );
    }

    // 6. Editing tools: context/read errors -> read_file first.
    if matches!(tool, "apply_patch" | "edit_file" | "multi_edit" | "write_file" | "smart_apply" | "smart_patch") {
        if err.contains("patch") || err.contains("context") || err.contains("not found") || err.contains("no such file") || err.contains("must read") || err.contains("read first") {
            return Some(
                "Re-read the file first with `read_file` (use start_line/end_line), then retry with the exact current context. Use `apply_patch` for edits to existing files and `write_file` for a new file; call `tool_help` with the tool name for its exact parameters.".to_string(),
            );
        }
    }

    // 7. Search tools.
    if matches!(tool, "grep_files" | "find_symbol" | "find_references" | "glob_files" | "directory_tree") {
        let alts = alternatives_for(tool, &["list_dir", "read_file", "grep_files"]);
        return Some(format!(
            "Check the path and arguments with `tool_help`; `grep_files` takes a regex in `query` and a directory in `dir`, while `read_file` reads one file. Visible fallbacks: {}.",
            join_tools(&alts)
        ));
    }

    // 8. Terminal / background jobs.
    if tool.starts_with("terminal_") {
        let alts = alternatives_for(tool, &["terminal_list", "terminal_open", "run_shell"]);
        return Some(format!(
            "Get a valid terminal id with `terminal_list`, open one with `terminal_open`, or run a one-shot command with `run_shell`. Visible fallbacks: {}.",
            join_tools(&alts)
        ));
    }
    if tool.starts_with("job_") {
        let alts = alternatives_for(tool, &["job_list", "run_shell"]);
        return Some(format!(
            "Get a valid job id with `job_list`; visible fallbacks: {}.",
            join_tools(&alts)
        ));
    }

    // 9. Automation / team / goal tools: point at the listing tool.
    if tool.starts_with("schedule_") || tool.starts_with("team_task_") || matches!(tool, "get_goal" | "create_goal" | "update_goal" | "workflow" | "ralph") {
        return Some(format!(
            "Call `tool_help` with tools: [\"{tool}\"] for the exact parameters; list existing items with the matching `*_list`/`get_goal` tool instead of guessing ids. If this is single-step work, do it directly with the file or shell tools."
        ));
    }

    // 10. Todo / skills / advisor / delegation.
    if tool == "todo_write" {
        return Some(
            "Call `tool_help` with tools: [\"todo_write\"] for the exact schema: send the full `items` list, pass `reason` for structural changes, and tick an item completed only after evidence exists. Use `view_task` to inspect task state.".to_string(),
        );
    }
    if tool == "use_skill" {
        return Some(
            "Call `use_skill` with no name to list installed skills, then pass the exact catalog name. Call `tool_help` with tools: [\"use_skill\"] for the schema.".to_string(),
        );
    }
    if tool == "consult_advisor" || tool == "spawn_agent" || tool == "ask_user" {
        return Some(format!(
            "Call `tool_help` with tools: [\"{tool}\"] for the exact arguments. If no UI/delegation is available, do the step directly with the file or shell tools and explain the limitation to the user."
        ));
    }

    // 11. Document tools.
    if tool.starts_with("document_") {
        let alts = alternatives_for(tool, &["read_file", "run_shell", "document_read"]);
        return Some(format!(
            "For plain text extraction from a local file use `read_file` (it handles PDF/DOCX/XLSX/PPTX/RTF). For a conversion/format failure, verify the format with `tool_help` or `run_shell` (`file`). Visible fallbacks: {}.",
            join_tools(&alts)
        ));
    }

    // 12. MCP forwarded tools.
    if tool.starts_with("mcp__") {
        return Some(format!(
            "`{tool}` is an MCP tool forwarded to its server. Check the exact name and parameters with `tool_help` (tools: [\"{tool}\"]). If that server/tool is unavailable, use the closest visible built-in tool or tell the user which MCP server failed."
        ));
    }

    // 13. tool_help / unknown name.
    if err.contains("unknown tool") || err.contains("tool not found") {
        return Some(
            "Call `tool_help` with no arguments to list the tools visible right now, or `tool_help(query: ...)` to search by capability.".to_string(),
        );
    }

    // 14. Generic fallback: any "unsupported / cannot / invalid" failure still
    // names the visible alternatives for this tool plus the schema lookup.
    let looks_like_wrong_tool = [
        "not supported",
        "unsupported",
        "cannot ",
        "can't ",
        "not a ",
        "does not ",
        "invalid",
        "unknown ",
        "missing ",
        "requires ",
        "must be",
        "not found",
    ]
    .iter()
    .any(|needle| err.contains(needle));
    if looks_like_wrong_tool {
        let alts = alternatives_for(tool, &[]);
        let alt_txt = if alts.iter().any(|a| a != "tool_help") {
            format!(" Visible alternatives for this capability: {}.", join_tools(&alts))
        } else {
            String::new()
        };
        return Some(format!(
            "Call `tool_help` with tools: [\"{tool}\"] for the exact parameters rather than guessing.{alt_txt}"
        ));
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_alternative_target_is_a_real_visible_tool() {
        for (from, targets) in ALTERNATIVES {
            for target in *targets {
                let registered = crate::tools::BUILTIN_TOOL_NAMES.contains(target)
                    || crate::tools::HOST_SURFACE_TOOLS.contains(target)
                    || crate::tools::MODEL_EXPOSED_TOOLS.contains(target);
                assert!(
                    registered || *target == "tool_help",
                    "{from}: alternative {target} is not a tool"
                );
            }
        }
    }

    #[test]
    fn hidden_gui_tools_are_never_recommended_in_cli() {
        crate::tool_surface::set_run_surface(crate::tool_surface::RunSurface::Cli);
        crate::tool_surface::set_config_override("auto");
        for tool in ["read_file", "read_media", "list_dir", "apply_patch", "run_shell"] {
            for alt in alternatives_for(tool, &[]) {
                assert!(!crate::tool_surface::hidden_now(&alt), "{tool} -> hidden {alt}");
            }
        }
        let g = guidance_for("read_file", &json!({"path": "/tmp/a.mp4"}), "binary file not supported by read_file").unwrap();
        assert!(!g.contains("workspace_read") && !g.contains("screenshot") && !g.contains("show_image"), "{g}");
        assert!(g.contains("run_shell"), "{g}");
        crate::tool_surface::set_run_surface(crate::tool_surface::RunSurface::Gui);
    }
}
