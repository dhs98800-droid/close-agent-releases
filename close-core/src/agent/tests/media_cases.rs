use super::*;

#[test]
fn system_prompt_tells_the_model_how_to_look_at_an_image() {
    let reg = crate::tool::ToolRegistry::new();
    crate::tools::register_builtins(&reg);
    let spec = reg.spec("read_file").expect("read_file registered");
    assert!(spec.description.contains("raster image"), "{}", spec.description);
    assert!(spec.description.contains("image-attachment"), "{}", spec.description);
    let wire = crate::tool_docs::wire_summary("read_file", &spec.description);
    assert!(wire.contains("raster image") && wire.contains("image-attachment"), "{wire}");
}

#[test]
fn vision_bridge_picks_up_screenshot_attach_output() {
    // v1.0.88: attach mode (screenshot with `path`) must reach the model the
    // same way a capture does. It emits `saved_path:` for exactly this scan.
    let p = "/Users/x/Pictures/chart.png";
    let result = format!(
        "attached for inspection: {p}\nsaved_path:{p}\nmime: image/png\nsize_bytes: 1234\nsource: attach\n"
    );
    let got = vision_candidate_paths("screenshot", &serde_json::json!({}), &result);
    assert_eq!(got, vec![p.to_string()]);
}

#[test]
fn reject_an_other_path_in_attach_mode() {
    // The attach output carries the same path twice; it must be de-duplicated
    // so the request does not carry the picture twice.
    let p = "/Users/x/Pictures/twice.png";
    let result = format!("saved_path:{p}\nimage: ![cap]({p})");
    let got = vision_candidate_paths("screenshot", &serde_json::json!({}), &result);
    assert_eq!(got.len(), 1, "path must be de-duplicated: {got:?}");
}

/// Extraction only: every figure line comes back verbatim, spaces already
/// percent-encoded the way `markdown_image_dest` writes them. The wiring
/// (that these lines actually reach the model) is covered end-to-end by
/// `show_image_paste_line_reaches_the_model_exactly_once`.
#[test]
fn paste_lines_from_result_keeps_every_figure() {
    let r = "shown: 2 image(s)\nimage: ![hi](/tmp/a%20b.png#w=600)\n\
             image: ![again](/tmp/c.png)";
    assert_eq!(
        paste_lines_from_result(r),
        vec![
            "image: ![hi](/tmp/a%20b.png#w=600)".to_string(),
            "image: ![again](/tmp/c.png)".to_string(),
        ],
        "every figure line must survive verbatim (spaces and #w= included)"
    );
    assert!(paste_lines_from_result("shown: 0 image(s)").is_empty());
    assert!(paste_lines_from_result("plain text, no figure").is_empty());
}

/// End-to-end wiring: the paste line must survive the vision bridge's
/// wholesale replacement of the tool result — and must appear EXACTLY ONCE
/// when the bridge declines the result (an `.svg`, whose MIME it refuses).
///
/// The second half is the regression guard for a real bug: carrying the line
/// outside the "result was replaced" branch duplicated every figure for svg.
#[test]
fn show_image_paste_line_reaches_the_model_exactly_once() {
    use crate::provider::ChatResponse;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// Emits one `show_image` call, then a final answer; records the last
    /// request it saw so the test can inspect the real tool message.
    struct Scripted {
        turn: AtomicUsize,
        args: serde_json::Value,
        seen: Arc<Mutex<Vec<ChatMessage>>>,
    }
    impl ModelProvider for Scripted {
        fn id(&self) -> &str {
            "scripted"
        }
        fn model(&self) -> &str {
            "scripted"
        }
        fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
            *self.seen.lock().unwrap() = req.messages.clone();
            if self.turn.fetch_add(1, Ordering::Relaxed) == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![ModelToolCall {
                        id: "call-1".into(),
                        name: "show_image".into(),
                        arguments: self.args.clone(),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("ok\n[DONE]"))
            }
        }
    }

    fn tool_message(paths: &[&std::path::Path]) -> String {
        let providers = Arc::new(ProviderRegistry::new());
        let seen = Arc::new(Mutex::new(Vec::new()));
        providers.register(Scripted {
            turn: AtomicUsize::new(0),
            args: serde_json::json!({
                "paths": paths.iter()
                    .map(|p| p.to_string_lossy().to_string())
                    .collect::<Vec<_>>()
            }),
            seen: seen.clone(),
        });
        let tools = Arc::new(RwLock::new(ToolRegistry::new()));
        tools
            .read()
            .register(crate::tools::show_image::ShowImageTool);
        let agent = Agent::new(
            providers,
            tools,
            AgentConfig {
                max_steps: 4,
                provider_id: "scripted".into(),
                vision_enabled: false,
                ..Default::default()
            },
        );
        let _ = agent.run("show it");
        let msgs = seen.lock().unwrap().clone();
        msgs.iter()
            .rev()
            .find(|m| {
                m.role == crate::provider::Role::Tool && m.name.as_deref() == Some("show_image")
            })
            .map(|m| m.content.clone())
            .unwrap_or_default()
    }

    let dir = std::env::temp_dir().join(format!("close_show_image_wire_{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok();

    // Raster: the bridge replaces the whole result, so the line has to be
    // carried over explicitly or the model never learns where to paste it.
    let png = dir.join("fig.png");
    std::fs::write(
        &png,
        [
            0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89,
        ],
    )
    .ok();
    // TWO figures on purpose: with a single-image fixture, an implementation
    // that keeps only the first line at the CALL SITE would still pass.
    let png2 = dir.join("fig2.png");
    std::fs::copy(&png, &png2).ok();
    let raster = tool_message(&[&png, &png2]);
    assert!(
        !raster.contains("shown:"),
        "the vision bridge should have replaced the raw result: {raster}"
    );
    assert_eq!(
        raster.matches("image: ![").count(),
        2,
        "every figure's paste line must reach the model: {raster}"
    );

    // SVG: no vision MIME -> candidates dropped -> the result is NOT
    // replaced, so its own line must not be appended a second time.
    let svg = dir.join("fig.svg");
    std::fs::write(&svg, b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>").ok();
    let vector = tool_message(&[&svg]);
    assert!(
        vector.contains("shown:"),
        "an svg result is not replaced, so the raw text must survive: {vector}"
    );
    assert_eq!(
        vector.matches("image: ![").count(),
        1,
        "the svg paste line must not be duplicated: {vector}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn vision_candidate_paths_reads_the_current_tool_format() {
    let args = serde_json::json!({});
    let out = "screenshot saved: /tmp/shot_1.png\nsaved_path:/tmp/shot_1.png\n\
               size_bytes: 1234\nimage: ![shot](/tmp/shot_1.png)";
    let got = vision_candidate_paths("screenshot", &args, out);
    assert_eq!(got, vec!["/tmp/shot_1.png".to_string()]);
}

#[test]
fn vision_candidate_paths_strips_the_width_hint() {
    let args = serde_json::json!({});
    let got = vision_candidate_paths("show_image", &args, "image: ![c](/a/b.png#w=320)");
    assert_eq!(got, vec!["/a/b.png".to_string()]);
}

#[test]
fn vision_candidate_paths_ignores_remote_and_non_images() {
    let args = serde_json::json!({});
    assert!(vision_candidate_paths("show_image", &args, "image: ![x](https://h/b.png)").is_empty());
    assert!(vision_candidate_paths("read_file", &args, "no refs here").is_empty());
    // read_file on a picture uses the requested path (any case of extension)
    let g = vision_candidate_paths(
        "read_file",
        &serde_json::json!({ "path": "/tmp/a.PNG" }),
        "x",
    );
    assert_eq!(g, vec!["/tmp/a.PNG".to_string()]);
    // svg is vector: never handed to a vision endpoint
    assert!(
        vision_candidate_paths("read_file", &serde_json::json!({ "path": "/a/b.svg" }), "x")
            .is_empty()
    );
}

#[test]
fn vision_candidate_paths_ignores_markdown_from_non_image_tools() {
    let args = serde_json::json!({});
    let text = format!("applied 1 edit\n![logo](/a/b{RASTER})\n1 file changed");
    for tool in [
        "edit_file",
        "write_file",
        "grep_files",
        "run_shell",
        "smart_apply",
    ] {
        let got = vision_candidate_paths(tool, &args, &text);
        assert!(
            got.is_empty(),
            "{tool} must not turn body text into an image attachment: {got:?}"
        );
    }
    // Control: the same text from a tool that really renders images IS taken.
    let ok = vision_candidate_paths("show_image", &args, &text);
    assert_eq!(ok, vec![format!("/a/b{RASTER}")]);
}

/// `saved_path:` stays a universal marker so plugins keep working.
#[test]
fn vision_candidate_paths_honours_saved_path_from_any_tool() {
    let args = serde_json::json!({});
    let path = format!("/a/b{RASTER}");
    let got = vision_candidate_paths("my_plugin_tool", &args, &format!("saved_path:{path}"));
    assert_eq!(got, vec![path]);
}

/// `read_file` on a text file that happens to contain image markdown must
/// contribute nothing: only the requested path is considered, and a `.md`
/// path is not an image.
#[test]
fn vision_candidate_paths_read_file_uses_only_its_requested_path() {
    let args = serde_json::json!({ "path": "/proj/README.md" });
    let body = format!("Project logo: ![logo](/proj/assets/logo{RASTER})");
    let got = vision_candidate_paths("read_file", &args, &body);
    assert!(
        got.is_empty(),
        "read_file must not attach what it merely read: {got:?}"
    );
}

#[test]
fn read_image_for_vision_encodes_real_bytes() {
    let dir = std::env::temp_dir().join(format!(
        "close-vis-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let file = dir.join("px.png");
    // The 8-byte PNG signature is enough: the encoder is byte-agnostic.
    std::fs::write(&file, [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]).expect("write png");

    let (mime, b64) = read_image_for_vision(file.to_str().unwrap()).expect("encoded");
    assert_eq!(mime, "image/png");
    assert_eq!(b64, "iVBORw0KGgo=");
    assert_eq!(b64.len() % 4, 0, "padding must make a valid base64 body");

    assert!(read_image_for_vision("/definitely/not/here.png").is_none());
    let not_an_image = file.to_str().unwrap().replace(".png", ".txt");
    assert!(read_image_for_vision(&not_an_image).is_none());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn large_photo_is_downscaled_before_transmission() {
    // A 4000px photo: far above the long-edge limit.
    let raw = synthetic_image(4000, 3000, "jpeg");
    let (mime, out) = shrink_for_vision(&raw, "image/jpeg").expect("must shrink");
    let decoded = image::load_from_memory(&out).expect("still decodable");
    assert!(
        decoded.width().max(decoded.height()) <= MAX_VISION_EDGE,
        "long edge {} exceeded the limit",
        decoded.width().max(decoded.height())
    );
    assert_eq!(mime, "image/jpeg");
    assert!(out.len() < raw.len(), "re-encode did not shrink anything");
    // Aspect ratio must survive: 4000x3000 stays 4:3.
    let ratio_in = 4000.0 / 3000.0;
    let ratio_out = decoded.width() as f64 / decoded.height() as f64;
    assert!((ratio_in - ratio_out).abs() < 0.02, "aspect ratio drifted");
}

#[test]
fn small_image_is_passed_through_untouched() {
    let raw = synthetic_image(320, 200, "png");
    assert!(
        shrink_for_vision(&raw, "image/png").is_none(),
        "a small image must not be re-encoded"
    );
}

#[test]
fn gif_is_never_re_encoded() {
    let raw = synthetic_image(64, 64, "png");
    assert!(shrink_for_vision(&raw, "image/gif").is_none());
}

#[test]
fn read_image_for_vision_refuses_non_image_bytes() {
    // The MIME comes from the file name, so a text file renamed to .png must
    // NOT be handed to a vision endpoint.
    let dir = std::env::temp_dir().join(format!(
        "close-vis2-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");

    let fake = dir.join("secret.png");
    std::fs::write(&fake, b"API_KEY=abcdef\n").expect("write");
    assert!(
        read_image_for_vision(fake.to_str().unwrap()).is_none(),
        "a non-image must not be shipped as image/png"
    );

    let real = dir.join("real.png");
    std::fs::write(
        &real,
        [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00],
    )
    .expect("write");
    assert!(
        read_image_for_vision(real.to_str().unwrap()).is_some(),
        "a real PNG signature must be accepted"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn read_image_for_vision_honours_the_path_policy() {
    // A denied location stays denied on the vision path too. `read_file`
    // refuses these, so the second read path must agree.
    for p in ["/etc/passwd.png", "/Windows/System32/x.png"] {
        assert!(
            crate::path_policy::is_refused(std::path::Path::new(p)),
            "{p} is expected to be refused by policy"
        );
        assert!(
            read_image_for_vision(p).is_none(),
            "{p} leaked through vision"
        );
    }
}

#[test]
fn parse_image_data_extracts_payload() {
    let result = "screenshot saved: C:\\t\\s.png\nsaved_path:C:\\t\\s.png\nsize_bytes: 123\n[IMAGE_DATA]data:image/png;base64,aGVsbG8=[/IMAGE_DATA]";
    let img = parse_image_data(result).expect("should parse");
    assert_eq!(img.mime, "image/png");
    assert_eq!(img.base64, "aGVsbG8=");
    assert_eq!(img.path.as_deref(), Some("C:\\t\\s.png"));
}

#[test]
fn parse_image_data_none_without_marker() {
    assert!(parse_image_data("no image here").is_none());
}

#[test]
fn extract_test_key_lines_pulls_failed_lines() {
    let output = "running 3 tests\n\
        test test_parse_json ... FAILED\n\
        test test_basic ... ok\n\
        test test_edge ... FAILED\n\
        \n\
        failures:\n\
        ---- test_parse_json stdout ----\n\
        thread 'test_parse_json' panicked at 'called Result::unwrap() on an Err value: ParseError', src/parser.rs:42\n\
        assertion failed: expected Ok(42), got Err(ParseError)\n\
        \n\
        test result: FAILED. 1 passed; 2 failed; 0 ignored\n";
    let key = extract_test_key_lines(output).unwrap();
    assert!(key.contains("FAILED"), "must contain FAILED: {key}");
    assert!(key.contains("ParseError"), "must contain error: {key}");
    assert!(
        key.contains("test_parse_json"),
        "must contain test name: {key}"
    );
    // Clean text with no markers returns None.
    assert!(extract_test_key_lines("all good, nothing wrong").is_none());
}
