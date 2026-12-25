//! `workspace_open` / `workspace_act` / `workspace_read` — the agent's hands on
//! Close Agent's embedded workspace (v1.0.107).
//!
//! These tools are thin, strict adapters: they validate the model's arguments,
//! route one request through [`crate::workspace::call`], and return the UI's
//! JSON answer verbatim. All DOM knowledge lives in the UI side
//! (`close-gui/web/workspace.js` + the injected bridge), so the tool surface
//! stays stable even if the rendering engine changes.
//!
//! Design rules:
//! * empty/unknown arguments produce an actionable error naming the valid
//!   values (the tool-surface audit asserts this for every built-in);
//! * a missing UI is an error, never a silent no-op — the model must know its
//!   action did not happen;
//! * nothing here touches the filesystem or the network, so the workspace tools
//!   are safe in plan mode and in sub-agents.

use crate::tool::{object_schema, str_param, Tool, ToolArgs, ToolOutput, ToolSpec};
use crate::workspace::{self, CallKind, WorkspaceView};

const OPEN_TIMEOUT_MS: u64 = 12_000;
const ACT_TIMEOUT_MS: u64 = 25_000;
const READ_TIMEOUT_MS: u64 = 12_000;

fn result_string(v: serde_json::Value) -> ToolOutput {
    serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string())
}

fn clamp_str(v: Option<&serde_json::Value>, max: usize) -> Option<String> {
    let s = v.and_then(|x| x.as_str())?.trim();
    if s.is_empty() {
        return None;
    }
    Some(s.chars().take(max).collect())
}

/// P2-64: text / selector / note are payloads, not addresses, but silently
/// cutting them still makes the action do only part of what the caller asked
/// while replying success. Refuse an over-limit value instead of truncating it.
fn bounded_arg(v: Option<&serde_json::Value>, what: &str, max: usize) -> anyhow::Result<Option<String>> {
    let Some(s) = v.and_then(|x| x.as_str()) else {
        return Ok(None);
    };
    if s.trim().is_empty() {
        return Ok(None);
    }
    let n = s.chars().count();
    if n > max {
        return Err(anyhow::anyhow!(
            "workspace: the `{what}` argument is {n} characters, past the {max}-character limit. It is NOT silently truncated (the action would apply only part of what you sent) — shorten it and retry."
        ));
    }
    Ok(Some(s.to_string()))
}

/// A `path` / `url` argument (T-P2-43).
///
/// Unlike free text, these are ADDRESSES: `clamp_str` trimmed them (a trailing
/// space can be part of a real filename) and cut anything over the limit, so a
/// 5000-character path became a valid-looking path pointing at a DIFFERENT file,
/// with no error. Verbatim, and refused when too long — an address is either the
/// one the caller meant or a mistake worth reporting.

fn num(v: Option<&serde_json::Value>) -> Option<f64> {
    v.and_then(|x| x.as_f64())
}

fn path_arg(v: Option<&serde_json::Value>, what: &str, max: usize) -> anyhow::Result<Option<String>> {
    let Some(s) = v.and_then(|x| x.as_str()) else {
        return Ok(None);
    };
    if s.trim().is_empty() {
        return Ok(None);
    }
    if s.chars().count() > max {
        return Err(anyhow::anyhow!(
            "{}: the `{what}` argument is {} characters, past the {max}-character limit. It is an address, not text, so it is NOT truncated (a cut path points somewhere else) — pass a shorter, correct one.",
            "workspace",
            s.chars().count()
        ));
    }
    Ok(Some(s.to_string()))
}

/// `workspace_open` — put something in front of the user.
pub struct WorkspaceOpenTool;

impl Tool for WorkspaceOpenTool {
    // The output IS a status envelope ({"ok": ...}); ok:false is a failed call.
    fn reports_status_json(&self) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "workspace_open".into(),
            // v1.0.125 (P2-1): purpose first, within the 200-char wire summary.
            description: "Show a page, file, folder, URL or terminal in the workspace panel. \
                The panel is on the right side; the message flow narrows, nothing is covered, \
                and the user can interact with what you open. Use it when a task produces \
                something the user should LOOK AT; do not use it for files you only read yourself."
                .into(),
            parameters: object_schema(
                vec![],
                serde_json::json!({
                    "path": str_param("File or folder to open (absolute, or relative to the workspace)"),
                    "url": str_param("http/https URL to load in the browser view"),
                    "view": {
                        "type": "string",
                        "enum": ["browser", "preview", "files", "terminal"],
                        "description": "Which workspace view to focus (inferred from the target when omitted)"
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let path = path_arg(args.get("path"), "path", 4096)?;
        let url = path_arg(args.get("url"), "url", 4096)?;
        let view_raw = clamp_str(args.get("view"), 32);
        if path.is_none() && url.is_none() && view_raw.is_none() {
            return Err(anyhow::anyhow!(
                "workspace_open: pass at least one of `path`, `url`, `view`. \
                 path=/abs/file.html | path=~/Desktop/out | url=https://example.com | view=terminal"
            ));
        }
        let mut view = None;
        if let Some(v) = view_raw.as_deref() {
            match WorkspaceView::parse(v) {
                Some(vv) => view = Some(vv.as_str()),
                None => {
                    return Err(anyhow::anyhow!(
                        "workspace_open: unknown view `{v}` — use browser | preview | files | terminal"
                    ))
                }
            }
        }
        let payload = serde_json::json!({
            "path": path,
            "url": url,
            "view": view,
        });
        match workspace::call(CallKind::Open, payload, OPEN_TIMEOUT_MS) {
            Ok(v) => Ok(result_string(v)),
            Err(e) => Err(anyhow::anyhow!("{e}")),
        }
    }
}

/// `workspace_act` — perform one real interaction inside the panel.
pub struct WorkspaceActTool;

impl Tool for WorkspaceActTool {
    // The output IS a status envelope ({"ok": ...}); ok:false is a failed call.
    fn reports_status_json(&self) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "workspace_act".into(),
            description: "Perform one real interaction in the embedded browser. \
                Actions include click / type / scroll / drag / key / select / navigate. \
                Target an element by `ref` from workspace_read, a CSS `selector`, or viewport `x`/`y`, \
                or drive the page with navigate / back / forward / reload / zoom. A visible virtual pointer performs each \
                step in front of the user, and the tool returns the page state afterwards so you can \
                verify the action really worked. Never use it to pay, delete or submit something \
                irreversible without asking the user first."
                .into(),
            parameters: object_schema(
                vec!["action"],
                serde_json::json!({
                    "action": {
                        "type": "string",
                        "enum": crate::workspace::ACTIONS,
                        "description": "Interaction to perform"
                    },
                    "ref": { "type": "integer", "description": "Element ref from workspace_read (preferred)" },
                    "selector": str_param("CSS selector, when no ref is available"),
                    "x": { "type": "number", "description": "Viewport x (click/move/drag start)" },
                    "y": { "type": "number", "description": "Viewport y (click/move/drag start)" },
                    "text": str_param("Text to type, key name for `key` (e.g. Enter), option text for `select`"),
                    "dx": { "type": "number", "description": "Horizontal delta for scroll/drag" },
                    "dy": { "type": "number", "description": "Vertical delta for scroll/drag" },
                    "url": str_param("Target URL for `navigate`"),
                    "zoom": { "type": "number", "description": "Zoom factor for `zoom` (0.25-3)" },
                    "note": str_param("One short sentence describing what this step does, shown next to the pointer")
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if action.is_empty() {
            return Err(anyhow::anyhow!(
                "workspace_act: missing `action` — one of {}",
                crate::workspace::ACTIONS.join(" | ")
            ));
        }
        if !workspace::is_action(&action) {
            return Err(anyhow::anyhow!(
                "workspace_act: unknown action `{action}` — use one of {}",
                crate::workspace::ACTIONS.join(" | ")
            ));
        }
        // Per-action required arguments, checked here so the model gets a clear
        // message instead of a UI-side timeout.
        let selector = bounded_arg(args.get("selector"), "selector", 512)?;
        let text = bounded_arg(args.get("text"), "text", 8192)?;
        let note = bounded_arg(args.get("note"), "note", 160)?;
        match action.as_str() {
            "type" | "key" | "select" => {
                if text.is_none() {
                    return Err(anyhow::anyhow!(
                        "workspace_act: `{action}` needs `text` (the characters to type, the key \
                         name such as Enter, or the option label to select)"
                    ));
                }
            }
            "navigate" => {
                let u = path_arg(args.get("url"), "url", 4096)?;
                match u {
                    Some(u) if u.starts_with("http://") || u.starts_with("https://") => {}
                    _ => {
                        return Err(anyhow::anyhow!(
                            "workspace_act: `navigate` needs an absolute `url` starting with http:// or https://"
                        ))
                    }
                }
            }
            "click" | "move" | "drag" => {
                let has_ref = args.get("ref").and_then(|v| v.as_u64()).is_some();
                let has_sel = selector.is_some();
                let has_xy = num(args.get("x")).is_some() && num(args.get("y")).is_some();
                if !has_ref && !has_sel && !has_xy {
                    return Err(anyhow::anyhow!(
                        "workspace_act: `{action}` needs a target: `ref` (from workspace_read), \
                         `selector`, or both `x` and `y`"
                    ));
                }
            }
            _ => {}
        }
        let payload = serde_json::json!({
            "action": action,
            "ref": args.get("ref").and_then(|v| v.as_u64()),
            "selector": selector,
            "x": num(args.get("x")),
            "y": num(args.get("y")),
            "text": text,
            "dx": num(args.get("dx")),
            "dy": num(args.get("dy")),
            "url": path_arg(args.get("url"), "url", 4096)?,
            "zoom": num(args.get("zoom")),
            "note": note,
        });
        match workspace::call(CallKind::Act, payload, ACT_TIMEOUT_MS) {
            Ok(v) => Ok(result_string(v)),
            Err(e) => Err(anyhow::anyhow!("{e}")),
        }
    }
}

/// `workspace_read` — see what the panel is showing.
pub struct WorkspaceReadTool;

impl Tool for WorkspaceReadTool {
    // The output IS a status envelope ({"ok": ...}); ok:false is a failed call.
    fn reports_status_json(&self) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "workspace_read".into(),
            description: "Read the embedded workspace state. \
                Returns visible text, interactive elements (with the refs workspace_act needs) \
                and page script errors. This is your verification channel for the built-in \
                browser — call it after an action instead of assuming it worked. \
                `what=text` returns more visible text, `what=elements` returns only the element list."
                .into(),
            parameters: object_schema(
                vec![],
                serde_json::json!({
                    "what": {
                        "type": "string",
                        "enum": ["state", "elements", "text"],
                        "description": "How much detail to return (default: state)"
                    },
                    "max_chars": { "type": "integer", "description": "Cap for visible text (default 4000)" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let what = clamp_str(args.get("what"), 16)
            .unwrap_or_else(|| "state".to_string())
            .to_ascii_lowercase();
        if !matches!(what.as_str(), "state" | "elements" | "text") {
            return Err(anyhow::anyhow!(
                "workspace_read: unknown `what` = `{what}` — use state | elements | text"
            ));
        }
        let max_chars = args
            .get("max_chars")
            .and_then(|v| v.as_u64())
            .unwrap_or(4000)
            .clamp(200, 20_000);
        let payload = serde_json::json!({ "what": what, "max_chars": max_chars });
        match workspace::call(CallKind::Read, payload, READ_TIMEOUT_MS) {
            Ok(v) => Ok(result_string(v)),
            Err(e) => Err(anyhow::anyhow!("{e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn install<F>(f: F)
    where
        F: Fn(workspace::WorkspaceCall) -> Result<serde_json::Value, String> + Send + Sync + 'static,
    {
        workspace::set_router(Some(Arc::new(f)));
    }

    /// T-P2-43: a `path`/`url` is an ADDRESS. It used to be trimmed and silently
    /// cut at the limit, so a 5000-character path became a valid-looking path
    /// pointing at a different file.
    #[test]
    fn an_oversized_path_is_refused_not_truncated_and_a_trailing_space_survives() {
        let long = format!("/tmp/{}", "x".repeat(5000));
        let err = path_arg(Some(&serde_json::json!(long)), "path", 4096)
            .unwrap_err()
            .to_string();
        assert!(err.contains("NOT truncated"), "{err}");
        // A trailing space can be part of a real filename: kept verbatim.
        let kept = path_arg(Some(&serde_json::json!("/tmp/a b ")), "path", 4096)
            .unwrap()
            .unwrap();
        assert_eq!(kept, "/tmp/a b ");
    }

    #[test]
    fn open_requires_a_target() {
        let _g = crate::test_support::lock_env();
        workspace::set_router(None);
        let err = WorkspaceOpenTool
            .run(serde_json::json!({}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("workspace_open"), "{err}");
        assert!(err.contains("path"), "{err}");
    }

    #[test]
    fn open_rejects_unknown_view() {
        let err = WorkspaceOpenTool
            .run(serde_json::json!({"view": "hologram"}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("browser | preview | files | terminal"), "{err}");
    }

    #[test]
    fn open_routes_path_and_view() {
        let _g = crate::test_support::lock_env();
        install(|c| {
            assert_eq!(c.kind, CallKind::Open);
            assert_eq!(c.payload["path"], "/tmp/x.html");
            assert_eq!(c.payload["view"], "browser");
            Ok(serde_json::json!({"ok": true, "view": "browser"}))
        });
        let out = WorkspaceOpenTool
            .run(serde_json::json!({"path": "/tmp/x.html", "view": "browser"}))
            .unwrap();
        assert!(out.contains("\"ok\": true"), "{out}");
        workspace::set_router(None);
    }

    #[test]
    fn act_requires_action_and_text() {
        let _g = crate::test_support::lock_env();
        let err = WorkspaceActTool
            .run(serde_json::json!({}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("action"), "{err}");
        let err = WorkspaceActTool
            .run(serde_json::json!({"action": "type"}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("text"), "{err}");
    }

    #[test]
    fn act_rejects_unknown_action_and_target_less_click() {
        let _g = crate::test_support::lock_env();
        let err = WorkspaceActTool
            .run(serde_json::json!({"action": "teleport"}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("click | move"), "{err}");
        let err = WorkspaceActTool
            .run(serde_json::json!({"action": "click"}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("ref"), "{err}");
    }

    #[test]
    fn act_routes_a_click() {
        let _g = crate::test_support::lock_env();
        install(|c| {
            assert_eq!(c.kind, CallKind::Act);
            assert_eq!(c.payload["action"], "click");
            assert_eq!(c.payload["ref"], 3);
            assert_eq!(c.timeout_ms, ACT_TIMEOUT_MS);
            Ok(serde_json::json!({"ok": true, "clicked": {"ref": 3}}))
        });
        let out = WorkspaceActTool
            .run(serde_json::json!({"action": "click", "ref": 3}))
            .unwrap();
        assert!(out.contains("clicked"), "{out}");
        workspace::set_router(None);
    }

    #[test]
    fn navigate_needs_absolute_url() {
        let _g = crate::test_support::lock_env();
        let err = WorkspaceActTool
            .run(serde_json::json!({"action": "navigate", "url": "example.com"}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("http"), "{err}");
    }

    #[test]
    fn read_routes_what_and_caps_text() {
        let _g = crate::test_support::lock_env();
        install(|c| {
            assert_eq!(c.kind, CallKind::Read);
            assert_eq!(c.payload["what"], "elements");
            assert_eq!(c.payload["max_chars"], 2000);
            Ok(serde_json::json!({"ok": true, "elements": []}))
        });
        let out = WorkspaceReadTool
            .run(serde_json::json!({"what": "elements", "max_chars": 2000}))
            .unwrap();
        assert!(out.contains("elements"), "{out}");
        workspace::set_router(None);
    }

    #[test]
    fn read_rejects_unknown_what() {
        let _g = crate::test_support::lock_env();
        let err = WorkspaceReadTool
            .run(serde_json::json!({"what": "pixels"}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("state | elements | text"), "{err}");
    }

    #[test]
    fn missing_ui_is_an_error_not_a_silent_ok() {
        let _g = crate::test_support::lock_env();
        workspace::set_router(None);
        let err = WorkspaceReadTool
            .run(serde_json::json!({}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("no workspace UI"), "{err}");
    }

    #[test]
    fn specs_are_named_and_require_action() {
        assert_eq!(WorkspaceOpenTool.spec().name, "workspace_open");
        assert_eq!(WorkspaceActTool.spec().name, "workspace_act");
        let spec = WorkspaceActTool.spec();
        assert!(spec.parameters["required"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("action")));
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// P2-64: an over-limit text/selector/note used to be cut silently and the
    /// action still ran. It must be refused before anything is routed.
    #[test]
    fn p2_64_over_limit_act_payloads_are_refused_not_truncated() {
        let _g = crate::test_support::lock_env();
        let routed = Arc::new(AtomicUsize::new(0));
        let routed_in = routed.clone();
        workspace::set_router(Some(Arc::new(move |_| {
            routed_in.fetch_add(1, Ordering::SeqCst);
            Ok(serde_json::json!({"ok": true}))
        })));
        let long_text = "x".repeat(9000);
        let err = WorkspaceActTool
            .run(serde_json::json!({"action": "type", "text": long_text}))
            .expect_err("over-limit text must be refused")
            .to_string();
        assert!(err.contains("NOT silently truncated"), "{err}");
        let err = WorkspaceActTool
            .run(serde_json::json!({"action": "click", "selector": "s".repeat(600)}))
            .expect_err("over-limit selector must be refused")
            .to_string();
        assert!(err.contains("selector"), "{err}");
        let err = WorkspaceActTool
            .run(serde_json::json!({"action": "type", "text": "hi", "note": "n".repeat(200)}))
            .expect_err("over-limit note must be refused")
            .to_string();
        assert!(err.contains("note"), "{err}");
        workspace::set_router(None);
        assert_eq!(routed.load(Ordering::SeqCst), 0, "refused calls must not reach the UI");
    }
}
