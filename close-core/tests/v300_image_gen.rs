//! v3.0 P5: image generation must fail honestly.
//!
//! The tests here are the failure paths, because the success path needs a real
//! image endpoint. What must never happen: a reported path with no file behind
//! it, or a "generated" sentence with no endpoint configured.

use close_core::tool::{Tool, ToolArgs};
use close_core::tools::generate_image::GenerateImageTool;

fn args(prompt: &str) -> ToolArgs {
    let mut m = serde_json::Map::new();
    m.insert("prompt".to_string(), serde_json::json!(prompt));
    ToolArgs::Object(m)
}

#[test]
fn an_empty_prompt_is_refused_without_calling_anything() {
    // P1-44: a refusal is a failed call (Err), not Ok text with success=true.
    let err = GenerateImageTool.run(args("   "))
        .expect_err("an empty prompt must be a failed call, not a success");
    assert!(err.to_string().contains("a prompt is required"), "{err}");
}

#[test]
fn a_failure_never_claims_a_saved_file() {
    // The isolated data root keeps the generated/ dir out of the real one.
    // P1-44: failure paths now return Err; the message still must not claim a file.
    match GenerateImageTool.run(args("a red square")) {
        Err(e) => {
            let out = e.to_string();
            assert!(!out.contains("saved: /"), "{out}");
            assert!(!out.contains("![generated image]"), "{out}");
        }
        Ok(out) => {
            if out.contains("failed") {
                assert!(!out.contains("saved: /"));
                assert!(!out.contains("![generated image]"));
            }
        }
    }
}

#[test]
fn the_tool_is_on_the_models_wire() {
    assert!(
        close_core::tools::MODEL_EXPOSED_TOOLS.contains(&"generate_image"),
        "generate_image is registered but the model cannot see it"
    );
}


// ---------------------------------------------------------------------------
// P1-44: an endpoint failure / empty picture is an Err failed call
// ---------------------------------------------------------------------------

static IMG_ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn with_image_home<R>(base_url: &str, f: impl FnOnce() -> R) -> R {
    let _g = IMG_ENV.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let prev = std::env::var("CLOSE_CODE_HOME").ok();
    std::env::set_var("CLOSE_CODE_HOME", tmp.path());
    let mut cfg = close_core::config::Config::default();
    cfg.image = close_core::config::ImageConfig {
        base_url: base_url.to_string(),
        api_key: String::new(),
        api_key_ref: None,
        model: "img-1".to_string(),
        size: String::new(),
    };
    cfg.save(&tmp.path().join("config.toml")).expect("write test config");
    let out = f();
    match prev {
        Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
        None => std::env::remove_var("CLOSE_CODE_HOME"),
    }
    out
}

fn spawn_image_mock(status: u16, body: &'static str) -> String {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in l.incoming().take(4) {
            let Ok(mut s) = stream else { break };
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = s.flush();
        }
    });
    format!("http://{}", addr)
}

#[test]
fn p1_44_endpoint_failure_is_an_error_not_ok_text() {
    let base = spawn_image_mock(500, r#"{"error":"boom"}"#);
    with_image_home(&base, || {
        let res = GenerateImageTool.run(args("a red square"));
        let err = res.expect_err("a failed image generation must be an Err");
        let msg = err.to_string();
        assert!(msg.contains("Image generation failed"), "{msg}");
        assert!(!msg.contains("saved: /"), "{msg}");
    });
}

#[test]
fn p1_44_empty_picture_payload_is_an_error_not_ok_text() {
    let base = spawn_image_mock(200, r#"{"data":[{"b64_json":""}]}"#);
    with_image_home(&base, || {
        let res = GenerateImageTool.run(args("a red square"));
        let err = res.expect_err("an empty picture payload must be an Err");
        assert!(err.to_string().contains("empty picture"), "{err}");
    });
}

