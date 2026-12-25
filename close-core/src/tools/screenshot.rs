use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct ScreenshotTool;

/// Returned when the caller supplies no `path`.
///
/// v1.0.92 removed screen capture from this tool. The failure mode it had was
/// not a crash but a trap: the model reached for the capture knobs (they were
/// the default), the platform refused (macOS withholds the Screen Recording
/// grant, and an ad-hoc signed build loses it on every update), and every turn
/// spent on it came back empty. With no capture path left, the schema cannot
/// invite the wrong call - but a model may still call with no arguments from
/// habit, so the error names the alternative explicitly.
const CAPTURE_DISABLED: &str = "screenshot: screen capture is disabled in this build. This tool \
     only attaches an image file that already exists on disk - pass `path` (absolute, \
     png/jpeg/gif/webp). There are no `source`/`app`/`window_id`/`area`/`save_to` parameters \
     any more. To look at something on screen, ask the user to save a picture and pass its \
     path, or use the `browser` tool's screenshot action for a page you are driving.";

impl Tool for ScreenshotTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "screenshot".into(),
            description: "Attach an image file that already exists on disk and hand it to YOU \
                (the model) so you can actually look at it. This is how you SEE a picture's \
                contents. \
                 \
                 SCREEN CAPTURE IS DISABLED in this build: there is no way to grab the screen, \
                 a window or a region, and no `source`/`app`/`window_id`/`display`/`area`/\
                 `save_to`/`max_dimension` parameters exist. Never call this tool expecting a \
                 fresh capture, and never tell the user you took a screenshot. \
                 \
                 The file is validated (path policy, size cap, magic bytes) and its bytes are \
                 attached to your next request. `read_file` on an image file does the same; \
                 use whichever reads better. This is the ONLY way to see what a picture \
                 contains - `show_image` renders to the USER and never to you. \
                 \
                 The result carries `saved_path:` plus a ready-to-use \
                 `image: ![caption](/abs/path)` line. Copy that line into your answer at the \
                 point the figure belongs: its position in your prose decides where the \
                 picture appears, and consecutive images become one collage."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["path"],
                serde_json::json!({
                    "path": {
                        "type": "string",
                        "description": "Absolute path of an existing image file (png, jpeg, gif \
                            or webp) to attach for inspection. A leading ~ is expanded; a \
                            relative path resolves against the workspace."
                    },
                    "caption": {
                        "type": "string",
                        "description": "Optional caption shown under the picture in the chat. \
                            It also becomes the markdown alt text in the result line."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let raw = args
            .get("path")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if raw.is_empty() {
            return Err(anyhow::anyhow!(CAPTURE_DISABLED));
        }
        attach_existing(raw, args.get("caption").and_then(|v| v.as_str()))
    }
}

/// Attach an existing image file so the model can actually see it.
///
/// Shares `crate::agent::validate_vision_image` with the agent's result-to-image
/// bridge: the path policy, size cap and magic-byte sniff are identical, so a
/// file that `read_file` would refuse cannot be smuggled in through here.
fn attach_existing(path: &str, caption: Option<&str>) -> anyhow::Result<ToolOutput> {
    let cap = caption.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("");
    let (canonical, mime) = crate::agent::validate_vision_image(path)
        .map_err(|e| anyhow::anyhow!("screenshot: {e}"))?;
    let size = std::fs::metadata(&canonical).map(|m| m.len()).unwrap_or(0);
    let dims = png_size(&canonical)
        .map(|(w, h)| format!("\nwidth: {w}\nheight: {h}"))
        .unwrap_or_default();
    // `saved_path:` is what `vision_candidate_paths` reads to attach the bytes
    // to the next request; the markdown line is what the model copies into its
    // prose to lay the figure out at a chosen position.
    Ok(format!(
        "attached for inspection: {}\nsaved_path:{}\nmime: {}\nsize_bytes: {}{}\nsource: attach\nimage: ![{}]({})",
        canonical.display(),
        canonical.display(),
        mime,
        size,
        dims,
        // v1.0.94: a space or `]` in either half used to break this line so the
        // model's copy rendered as literal text instead of a picture.
        crate::util::markdown_alt(cap),
        crate::util::markdown_image_dest(&canonical.display().to_string())
    ))
}

/// Minimal PNG header reader — width/height from the IHDR chunk.
fn png_size(path: &std::path::Path) -> Option<(u32, u32)> {
    let data = std::fs::read(path).ok()?;
    if data.len() < 24 || &data[0..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
    Some((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    // v1.0.92 — attach-only. Capture was removed because it could not work on
    // macOS without a TCC grant that an ad-hoc signed build keeps losing, and
    // leaving it advertised made the model burn turns on a dead end.

    /// Smallest valid 1x1 PNG: signature + IHDR enough for the sniff.
    const PNG_1X1: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, //
        0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D', b'R', //
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, //
        0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89,
    ];

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("close-attach-{}-{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn attach_mode_returns_a_path_the_vision_bridge_can_read() {
        let dir = scratch("ok");
        let img = dir.join("chart.png");
        std::fs::write(&img, PNG_1X1).unwrap();

        let out = ScreenshotTool
            .run(serde_json::json!({
                "path": img.to_string_lossy(),
                "caption": "revenue by month",
            }))
            .expect("attach mode should succeed");

        // `saved_path:` is the exact key `vision_candidate_paths` scans for.
        assert!(out.contains("saved_path:"), "vision bridge key missing: {out}");
        assert!(out.contains("source: attach"));
        assert!(out.contains("size_bytes:"));
        assert!(out.contains("revenue by month"), "caption should survive");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn attach_mode_rejects_bytes_that_only_claim_to_be_an_image() {
        let dir = scratch("fake");
        let fake = dir.join("notes.png");
        std::fs::write(&fake, b"this is plain text, not a picture at all").unwrap();

        let err = ScreenshotTool
            .run(serde_json::json!({ "path": fake.to_string_lossy() }))
            .expect_err("must not accept a text file");
        assert!(
            err.to_string().contains("magic bytes"),
            "the reason should name the real cause, got: {err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn attach_mode_refuses_paths_outside_the_policy() {
        // The Close data directory is off limits to every tool.
        let secret = crate::paths::data_root().join("journal").join("x.png");

        let err = ScreenshotTool
            .run(serde_json::json!({ "path": secret.to_string_lossy() }))
            .expect_err("policy must refuse this path");
        let msg = err.to_string();
        assert!(
            msg.contains("refusing") || msg.contains("cannot read"),
            "expected a policy refusal, got: {msg}"
        );
    }

    #[test]
    fn attach_mode_reports_a_missing_file_without_panicking() {
        let dir = scratch("missing");
        let ghost = dir.join("does-not-exist.png");

        let err = ScreenshotTool
            .run(serde_json::json!({ "path": ghost.to_string_lossy() }))
            .expect_err("missing file must be an error");
        assert!(err.to_string().contains("cannot read"), "got: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_parameters_are_no_longer_honoured_and_cannot_be_used() {
        // A model that still passes the old capture knobs must get the attach
        // behaviour, never a capture - and must not be told it captured
        // anything. Here `path` exists, so the stale knobs are simply ignored.
        let dir = scratch("stale");
        let img = dir.join("pic.png");
        std::fs::write(&img, PNG_1X1).unwrap();

        let out = ScreenshotTool
            .run(serde_json::json!({
                "path": img.to_string_lossy(),
                "source": "area",
                "width": 10,
                "height": 10,
                "save_to": dir.join("ignored.png").to_string_lossy(),
            }))
            .expect("attach must not depend on any capture knob");
        assert!(out.contains("source: attach"));
        assert!(
            !dir.join("ignored.png").exists(),
            "save_to must not be honoured any more"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_path_is_an_actionable_error() {
        let err = ScreenshotTool
            .run(serde_json::json!({}))
            .expect_err("no path must be an error");
        let msg = err.to_string();
        assert!(msg.contains("disabled"), "should say capture is gone: {msg}");
        assert!(msg.contains("path"), "should name the way forward: {msg}");
    }

    #[test]
    fn blank_path_is_the_same_actionable_error() {
        // Whitespace must not be treated as a path, and must not fall through to
        // a capture that no longer exists.
        for blank in ["", "   ", "\t\n"] {
            let err = ScreenshotTool
                .run(serde_json::json!({ "path": blank }))
                .expect_err("blank path must be an error");
            assert!(
                err.to_string().contains("disabled"),
                "blank path should reach the same message, got: {err}"
            );
        }
    }

    #[test]
    fn spec_advertises_attach_only() {
        let t = ScreenshotTool;
        let spec = t.spec();
        assert_eq!(spec.name, "screenshot");

        // `path` must be REQUIRED: an optional path is what let the old schema
        // be read as "capture by default".
        let req = spec.parameters["required"]
            .as_array()
            .expect("required array");
        assert_eq!(req.len(), 1, "exactly one required parameter");
        assert_eq!(req[0], "path");

        let props = spec.parameters["properties"].as_object().expect("properties");
        assert!(props.contains_key("path"));
        assert!(props.contains_key("caption"));
        assert_eq!(props.len(), 2, "no other parameter may be advertised");

        // Every capture knob must be gone from the schema, otherwise the model
        // is invited to a call that cannot work.
        for gone in [
            "source",
            "app",
            "window_id",
            "background",
            "display",
            "x",
            "y",
            "width",
            "height",
            "save_to",
            "max_dimension",
        ] {
            assert!(
                !props.contains_key(gone),
                "capture parameter `{gone}` must not be advertised"
            );
        }

        // The description must not promise a capture either.
        let d = spec.description.to_lowercase();
        assert!(d.contains("disabled"), "description must say capture is off");
        assert!(
            !d.contains("capture the screen") && !d.contains("save it as a png"),
            "description must not describe capturing"
        );
    }
}
