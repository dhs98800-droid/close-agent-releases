//! `show_image` — embed one or more local images into the chat transcript.
//!
//! v1.0.73: the model can place figures exactly where it wants them. Each call
//! is rendered inline at the point it happens, so interleaving text and images
//! (a screenshot between two paragraphs) is just the model's choice of call
//! order. The images are also written as markdown references so the transcript
//! stays readable if it is re-rendered later.

use std::path::{Path, PathBuf};

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct ShowImageTool;

/// Extensions we are willing to inline. A model writing a `.txt` by mistake
/// gets an explicit error instead of a broken <img> in the UI.
const IMAGE_EXT: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "avif", "svg",
];

impl Tool for ShowImageTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "show_image".into(),
            description: "Render a local image so the USER sees it; the call alone only fills \
                the tool card — copy the returned \"image: ![](/abs/path)\" line into your \
                answer where the figure belongs. \
                This is a LAYOUT tool: it changes what the user sees and returns \
                only text. It does NOT show the image to you — you cannot read, \
                inspect or analyse a picture by calling it. Use it for screenshots, \
                charts and diagrams you produced, when the image itself is part of \
                what you are delivering. \
                \
                To LOOK at a picture yourself: call `read_file` on it (an image file \
                is attached to your context as multimodal content automatically), or \
                call `screenshot` again — a fresh screenshot is attached the same way. \
                Never call show_image in order to find out what an image contains. \
                \
                Placement: this tool call finishes before your answer is written, so \
                the position of the call does not control layout. The returned line \
                `image: ![caption](/abs/path.png#w=N)` does: copy it into your answer \
                at the point the figure belongs. Images placed between two paragraphs \
                render between them, clamped to the text column; consecutive images \
                become one collage."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["paths"],
                serde_json::json!({
                    "paths": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Absolute paths of the images to show, in display order."
                    },
                    "caption": {
                        "type": "string",
                        "description": "Optional caption shown under each image."
                    },
                    "max_width": {
                        "type": "integer",
                        "minimum": 80,
                        "description": "Optional CSS max-width in pixels for the rendered image."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let mut paths: Vec<String> = Vec::new();
        if let Some(arr) = args.get("paths").and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(s) = v.as_str() {
                    let s = s.trim();
                    if !s.is_empty() {
                        paths.push(s.to_string());
                    }
                }
            }
        }
        if paths.is_empty() {
            if let Some(single) = args.get("path").and_then(|v| v.as_str()) {
                let s = single.trim();
                if !s.is_empty() {
                    paths.push(s.to_string());
                }
            }
        }
        if paths.is_empty() {
            return Err(anyhow::anyhow!(
                "show_image: pass at least one absolute path in `paths`"
            ));
        }

        let caption = args
            .get("caption")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let max_width = args.get("max_width").and_then(|v| v.as_u64());

        let mut out = String::new();
        let mut shown = 0usize;
        let mut skipped: Vec<String> = Vec::new();

        for raw in &paths {
            let p = PathBuf::from(raw);
            let canonical = match std::fs::canonicalize(&p) {
                Ok(c) => c,
                Err(_) => {
                    skipped.push(format!("{raw}: not found"));
                    continue;
                }
            };
            if !canonical.is_file() {
                skipped.push(format!("{raw}: not a file"));
                continue;
            }
            if !has_image_ext(&canonical) {
                skipped.push(format!("{raw}: not an image"));
                continue;
            }
            // v1.0.73: same unified path policy as `read_file`. An image is
            // still file content, and embedding it means uploading its bytes,
            // so a `.png` parked inside `~/.ssh` must not become a loophole
            // around the credentials refusal.
            if crate::path_policy::is_refused(&canonical) {
                skipped.push(format!("{raw}: refused by path policy"));
                continue;
            }
            let size = std::fs::metadata(&canonical).map(|m| m.len()).unwrap_or(0);
            if size == 0 {
                skipped.push(format!("{raw}: empty file"));
                continue;
            }
            if size > 24 * 1024 * 1024 {
                skipped.push(format!("{raw}: larger than 24 MB"));
                continue;
            }
            // v1.0.80: we no longer embed the bytes, but a read failure is
            // still worth reporting instead of handing the renderer a path it
            // cannot open.
            if let Err(e) = std::fs::read(&canonical) {
                skipped.push(format!("{raw}: {e}"));
                continue;
            }
            // v1.0.76: `#w=N` is read by the web renderer and becomes
            // `max-width: min(100%, Npx)`. Without it `max_width` was a
            // documented parameter that silently did nothing.
            let width_frag = match max_width {
                Some(w) => format!("#w={w}"),
                None => String::new(),
            };
            // The `image: ` prefix is the contract documented in manual.md —
            // the model copies this exact line into its prose.
            out.push_str(&format!(
                "\nimage: ![{}]({}{})\n",
                crate::util::markdown_alt(&caption.clone().unwrap_or_default()),
                crate::util::markdown_image_dest(&canonical.display().to_string()),
                width_frag
            ));

            shown += 1;
        }

        if shown == 0 {
            return Err(anyhow::anyhow!(
                "show_image: nothing to show — {}",
                skipped.join("; ")
            ));
        }
        let mut head = format!("shown: {shown} image(s)");
        if !skipped.is_empty() {
            head.push_str(&format!("\nskipped: {}", skipped.join("; ")));
        }
        Ok(format!("{head}{out}"))
    }
}

fn has_image_ext(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| IMAGE_EXT.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_advertises_paths() {
        let t = ShowImageTool;
        assert_eq!(t.spec().name, "show_image");
        let p = &t.spec().parameters["properties"];
        assert!(p.get("paths").is_some());
        assert!(p.get("caption").is_some());
    }

    /// The placement step MUST survive `wire_summary`'s first-sentence trim.
    ///
    /// It used to sit at character 806 of the description, so the only text the
    /// model ever received was "Render images in the chat UI so the USER can see
    /// them." — it learned the audience but not that the returned line has to be
    /// pasted into the answer, which made the tool look useless in practice.
    #[test]
    fn wire_summary_carries_the_paste_step() {
        let desc = ShowImageTool.spec().description;
        let wire = crate::tool_docs::wire_summary("show_image", &desc);
        // Visible with `-- --nocapture`; this IS the string the model receives.
        println!("show_image wire summary ({} chars): {wire}", wire.chars().count());
        assert!(
            wire.contains("copy the returned"),
            "the wire summary lost the placement step: {wire}"
        );
        assert!(
            wire.chars().count() <= 200,
            "wire summary must fit the 200-char cap, got {}: {wire}",
            wire.chars().count()
        );
        assert!(
            wire.trim_end().ends_with('.'),
            "the wire summary must stay one complete sentence: {wire}"
        );
    }

    #[test]
    fn missing_paths_is_an_error() {
        let r = ShowImageTool.run(serde_json::json!({}));
        let e = r.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(e.contains("at least one"), "{e}");
    }

    #[test]
    fn non_image_is_rejected() {
        let dir = std::env::temp_dir().join("close_show_image_test");
        std::fs::create_dir_all(&dir).ok();
        let f = dir.join("note.txt");
        std::fs::write(&f, b"hello").ok();
        let r = ShowImageTool.run(serde_json::json!({ "paths": [f.to_string_lossy()] }));
        let e = r.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(e.contains("not an image"), "{e}");
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn image_is_embedded_with_mime() {
        let dir = std::env::temp_dir().join("close_show_image_test");
        std::fs::create_dir_all(&dir).ok();
        let f = dir.join("dot.png");
        // 1x1 transparent PNG header + minimal payload.
        let png: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89,
        ];
        std::fs::write(&f, png).ok();
        let r = ShowImageTool
            .run(serde_json::json!({ "paths": [f.to_string_lossy()], "caption": "hi" }))
            .unwrap();
        assert!(r.contains("shown: 1"), "{r}");
        // v1.0.80: the result must NOT carry the payload. Embedding it used to
        // cost the model tens of thousands of tokens on every later request,
        // and `truncate_output` clipped it anyway so the closing marker never
        // survived and the image never rendered. The renderer gets the path
        // through `images` on `tool_call_finished` instead.
        assert!(
            r.len() < 500,
            "tool result must stay small, got {} chars: {r}",
            r.len()
        );
        assert!(r.contains("image: !["), "markdown line missing: {r}");
        // v1.0.76: the caption is the markdown alt text now — that is what the
        // renderer turns into a visible <figcaption>. The old `caption: …`
        // hint was removed because nothing consumed it.
        assert!(r.contains("![hi]("), "caption lost: {r}");
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn max_width_rides_on_the_image_url() {
        // v1.0.76: `max_width` used to be appended as inert text. It must be a
        // URL fragment the renderer turns into `max-width: min(100%, Npx)`.
        let dir = std::env::temp_dir().join(format!("close_show_w_{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        let f = dir.join("w.png");
        let png: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89,
        ];
        std::fs::write(&f, png).ok();
        let r = ShowImageTool
            .run(serde_json::json!({
                "paths": [f.to_string_lossy()],
                "max_width": 320
            }))
            .unwrap();
        assert!(r.contains("#w=320"), "width fragment missing: {r}");
        assert!(!r.contains("max_width:"), "dead hint text came back: {r}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
