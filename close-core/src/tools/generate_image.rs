//! generate_image - ask the configured provider for a picture, save it, show it.
//!
//! Close could already UNDERSTAND images but not make one. This tool fills that
//! gap with the endpoint the user already configured: an OpenAI-compatible
//! /images/generations, saved under the data root so the result is a real file
//! (a deliverable), not a URL that expires.
//!
//! The failure path is the point. A generator that "succeeds" without a key, or
//! writes a zero-byte file and reports a path, is worse than no tool at all:
//! the user clicks the result and finds nothing there. Every failure below
//! returns an error WITH the reason, and never a path.

use std::path::PathBuf;

use crate::tool::{object_schema, str_param, Tool, ToolArgs, ToolOutput, ToolSpec};

/// The same call the tool makes, exposed so Settings can offer "Test connection".
///
/// Returns the picture size on success and a human-readable, key-free reason on
/// failure. Writes nothing: a probe must not litter the data directory.
pub fn probe(image: &crate::config::ImageConfig) -> Result<usize, String> {
    if !image.is_configured() {
        return Err("Not configured: set the endpoint and model first".to_string());
    }
    match generate(
        &image.base_url,
        &image.api_key,
        &image.model,
        "a small red square on white",
        image.size_or_default(),
    ) {
        Ok(bytes) => Ok(bytes.len()),
        Err(e) => Err(format!("{}: {e}", classify_failure(&e.to_string()))),
    }
}

/// Name the failing rung so the message is actionable rather than "it failed".
pub fn classify_failure(err: &str) -> &'static str {
    let e = err.to_ascii_lowercase();
    if e.contains("401") || e.contains("403") || e.contains("unauthorized") || e.contains("invalid api key") {
        "API key rejected"
    } else if e.contains("404") || e.contains("not found") {
        "endpoint has no such API"
    } else if e.contains("non-json") || e.contains("no b64_json") || e.contains("base64") {
        "response is not an image"
    } else if e.contains("empty picture") {
        "returned a 0-byte image"
    } else if e.contains("timed out") || e.contains("timeout") {
        "request timed out"
    } else if e.contains("400") {
        "request rejected (model or size unsupported)"
    } else {
        "endpoint error"
    }
}

pub struct GenerateImageTool;

/// Where a generated picture lands: <data>/generated/.
fn output_dir() -> PathBuf {
    // v3.0 R2-E: the RUN'S WORKSPACE, not the data directory. A picture the
    // agent made is a deliverable like any other file it wrote, and the data
    // directory is a place the user never opens.
    let base = crate::tools::use_skill::current_workspace();
    let base = if base.as_os_str().is_empty() {
        std::env::current_dir().unwrap_or_else(|_| crate::paths::data_root())
    } else {
        base
    };
    base.join("generated")
}

/// The endpoint + key + model to generate with.
///
/// Resolution mirrors the chat path: the [model] section first, then the first
/// profile with a base_url. None means there is nothing to call.
fn endpoint() -> Option<crate::config::ImageConfig> {
    let cfg = crate::config::Config::load_auto();
    if cfg.image.is_configured() {
        return Some(cfg.image.clone());
    }
    None
}

/// POST /images/generations and return the decoded PNG bytes.
fn generate(
    base_url: &str,
    api_key: &str,
    model: &str,
    prompt: &str,
    size: &str,
) -> anyhow::Result<Vec<u8>> {
    let url = format!("{}/images/generations", base_url.trim_end_matches('/'));
    let mut body = serde_json::json!({
        "prompt": prompt,
        "n": 1,
        "size": size,
        "response_format": "b64_json",
    });
    if !model.trim().is_empty() {
        body["model"] = serde_json::json!(model);
    }
    // v3.0 R13-A: the image endpoint is a provider endpoint (its base_url is
    // auto-allowed in strict mode), not an arbitrary page fetch.
    crate::net::check("provider:image", &url)?;
    let client = crate::net::blocking_builder_for("provider:image", &url)
        .timeout(std::time::Duration::from_secs(180))
        .build()?;
    let mut req = client.post(&url).json(&body);
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key);
    }
    let res = req.send()?;
    let status = res.status();
    let text = res.text().unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow::anyhow!(
            "image endpoint returned HTTP {status}: {}",
            text.chars().take(400).collect::<String>()
        ));
    }
    let v: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| anyhow::anyhow!("image endpoint returned non-JSON: {e}"))?;
    let b64 = v["data"][0]["b64_json"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("image endpoint returned no b64_json data"))?;
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| anyhow::anyhow!("image payload was not valid base64: {e}"))?;
    if bytes.is_empty() {
        return Err(anyhow::anyhow!("image endpoint returned an empty picture"));
    }
    Ok(bytes)
}

impl Tool for GenerateImageTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "generate_image".into(),
            description: "Generate an image from a prompt. Use it when the user asks you to draw, illustrate or generate an image. It calls the configured provider's /images/generations endpoint; if no endpoint or key is configured it says so and does NOT pretend to have made a picture.".into(),
            parameters: object_schema(
                vec!["prompt"],
                serde_json::json!({
                    "prompt": str_param("What to draw. Be concrete: subject, style, composition."),
                    "size": str_param("Square by default: 1024x1024, 1792x1024 or 1024x1792.")
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let prompt = args
            .get("prompt")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if prompt.is_empty() {
            // P1-44: a failure is an Err, never Ok text (success=true).
            return Err(anyhow::anyhow!(
                "generate_image: a prompt is required. Say what to draw."
            ));
        }
        // Tier 1: not configured. The ONLY correct answer is a pointer to the
        // settings panel and ZERO network traffic — a request to an unconfigured
        // endpoint is how "it silently did nothing" starts.
        let Some(image) = endpoint() else {
            return Err(anyhow::anyhow!(
                "Image generation is not configured: set the endpoint and model in Settings -> Image generation. No request was sent and no image was generated."
            ));
        };
        let base_url = image.base_url.clone();
        let api_key = image.api_key.clone();
        let model = image.model.clone();
        let size = args
            .get("size")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(image.size_or_default())
            .to_string();
        let dir = output_dir();
        std::fs::create_dir_all(&dir)
            .map_err(|e| anyhow::anyhow!("cannot create {}: {e}", dir.display()))?;
        let bytes = match generate(&base_url, &api_key, &model, &prompt, &size) {
            Ok(b) => b,
            // Tier 2: configured but failed. Say which rung failed, never echo
            // the key, and never leave a half-written file behind.
            Err(e) => {
                let reason = classify_failure(&e.to_string());
                return Err(anyhow::anyhow!(
                    "Image generation failed ({reason}): {e}\n\
                     No file was saved. Endpoint {base_url}, model {model}.\n\
                     Check the endpoint, model and key in Settings -> Image generation; the endpoint must really support /images/generations."
                ));
            }
        };
        let name = format!("{}.png", uuid::Uuid::new_v4());
        let path = dir.join(&name);
        std::fs::write(&path, &bytes)
            .map_err(|e| anyhow::anyhow!("cannot write {}: {e}", path.display()))?;
        // A generated picture is a file this turn created: register it with the
        // journal so it appears in the deliverables index (and can be undone).
        // P2-91: a failed registration used to be discarded with `let _ =`,
        // silently dropping the file from the deliverables index and from
        // manifest-based undo. The picture is saved, so report the failure.
        let mut journal_warning = String::new();
        if let Err(e) = crate::journal::record_created(&crate::journal::current_task(), &path) {
            journal_warning = format!(
                "\nWARNING: could not register this picture in the turn journal ({e}); it is NOT in the deliverables index and cannot be undone via the manifest."
            );
        }
        let written = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if written == 0 {
            let _ = std::fs::remove_file(&path);
            return Err(anyhow::anyhow!(
                "generate_image failed: the provider returned an empty picture; nothing was saved."
            ));
        }
        Ok(format!(
            "generated {size} picture ({written} bytes) from {prompt:?}\nsaved: {}\n\n![generated image]({})\n\nThe file is a real deliverable: point the user at this path.{journal_warning}",
            path.display(),
            path.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_prompt_is_a_failed_call() {
        let err = GenerateImageTool
            .run(serde_json::json!({}))
            .expect_err("an empty prompt must fail");
        assert!(err.to_string().contains("prompt is required"), "{}", err);
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// P2-91: record_created failure was discarded with `let _ =`, so the
    /// generated file vanished from the deliverables index/undo manifest with
    /// no warning. With a corrupt task manifest the tool must surface it.
    #[test]
    fn p2_91_journal_registration_failure_is_reported() {
        let _g = crate::test_support::lock_env();
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let data = root.path().join("data");
        let ws = root.path().join("ws");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&ws).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = s.read(&mut buf);
                let body = r#"{"data":[{"b64_json":"aGVsbG8="}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
            }
        });

        let mut cfg = crate::config::Config::default();
        cfg.image.base_url = format!("http://{addr}");
        cfg.image.model = "mock".into();
        cfg.image.api_key = "k".into();
        std::fs::write(home.join("config.toml"), toml::to_string(&cfg).unwrap()).unwrap();

        let prev_home = std::env::var("CLOSE_CODE_HOME").ok();
        let prev_data = std::env::var("CLOSE_CODE_DATA_DIR").ok();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
        let prev_ws = crate::sandbox::Policy::current().workspace().to_path_buf();
        crate::sandbox::set_workspace(&ws);
        let task = format!("p2c-91-{}", std::process::id());
        crate::journal::set_current_task(&task);
        let jdir = crate::journal::journal_dir(&task);
        std::fs::create_dir_all(&jdir).unwrap();
        std::fs::write(jdir.join("manifest.json"), b"{ not a manifest").unwrap();

        let res = GenerateImageTool.run(serde_json::json!({"prompt": "a tiny test"}));
        crate::journal::set_current_task("");
        crate::sandbox::set_workspace(prev_ws);
        match prev_home {
            Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
            None => std::env::remove_var("CLOSE_CODE_HOME"),
        }
        match prev_data {
            Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v),
            None => std::env::remove_var("CLOSE_CODE_DATA_DIR"),
        }
        let out = res.expect("the picture itself was saved").to_string();
        assert!(out.contains("WARNING"), "missing journal warning: {out}");
        assert!(out.contains("NOT in the deliverables index"), "{out}");
    }
}
