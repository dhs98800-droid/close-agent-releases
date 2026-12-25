//! v4.2.1 regression tests: CLI credential-slot handling (real binary).
//!
//! Each case runs `close` against a throwaway CLOSE_CODE_HOME and a file-backed
//! test keyring (CLOSE_CODE_KEYRING=file:<dir>), so no real keychain or user
//! config is touched. The last test drives a real chat request to a loopback
//! mock and asserts the Authorization header carries the NEW key.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use close_core::config::{Config, ModelProfile};

fn root(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "close-v421-cli-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn encode_id(id: &str) -> String {
    let mut out = String::new();
    for b in id.as_bytes() {
        if b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_' || *b == b'.' {
            out.push(*b as char);
        } else {
            out.push_str(&format!("_{:02x}", b));
        }
    }
    out
}

fn seed_secret(home: &Path, id: &str, value: &str) {
    let dir = home.join("keyring");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{}.key", encode_id(id))), value).unwrap();
}

fn read_secret(home: &Path, id: &str) -> Option<String> {
    std::fs::read_to_string(home.join("keyring").join(format!("{}.key", encode_id(id)))).ok()
}

fn run_in(home: &Path, args: &[&str]) -> Output {
    let tools_dir = home.join("tools");
    std::fs::create_dir_all(&tools_dir).ok();
    let keyring = format!("file:{}", home.join("keyring").display());
    Command::new(env!("CARGO_BIN_EXE_close"))
        .args(args)
        .current_dir(home)
        .env("CLOSE_CODE_DATA_DIR", home)
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_TOOLS_DIR", &tools_dir)
        .env("CLOSE_CODE_KEYRING", &keyring)
        .env("NO_COLOR", "1")
        .env_remove("CLOSE_PERMISSION_ALLOW")
        .env_remove("CLOSE_PERMISSION_DENY")
        .output()
        .expect("the close binary must run")
}

fn combined(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn write_config(home: &Path, model_base: &str, profile_base: &str) {
    let mut cfg = Config::default();
    let mut m = cfg.model.clone().unwrap_or_default();
    m.active_profile = Some("deepseek-flash".into());
    m.base_url = model_base.into();
    m.model_name = "deepseek-flash".into();
    m.api_key.clear();
    m.api_key_ref = Some("keyring:model".into());
    m.wire_api = "openai".into();
    cfg.model = Some(m);
    cfg.profiles = vec![ModelProfile {
        name: "deepseek-flash".into(),
        vendor: "custom".into(),
        base_url: profile_base.into(),
        api_key: String::new(),
        api_key_ref: Some("keyring:profile:deepseek-flash".into()),
        model: "deepseek-flash".into(),
        wire_api: "openai".into(),
        context_window: 128_000,
        ..Default::default()
    }];
    cfg.save(&home.join("config.toml")).unwrap();
}

fn write_model_only_config(home: &Path, base: &str) {
    let mut cfg = Config::default();
    let mut m = cfg.model.clone().unwrap_or_default();
    m.active_profile = None;
    m.base_url = base.into();
    m.model_name = "deepseek-flash".into();
    m.api_key.clear();
    m.api_key_ref = Some("keyring:model".into());
    m.wire_api = "openai".into();
    cfg.model = Some(m);
    cfg.profiles.clear();
    cfg.save(&home.join("config.toml")).unwrap();
}

fn raw_config(home: &Path) -> String {
    std::fs::read_to_string(home.join("config.toml")).unwrap()
}

/// Loopback model endpoint that records every request and answers both
/// streaming SSE and non-streaming JSON, depending on the request body.
fn spawn_model_mock() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let addr = listener.local_addr().expect("addr");
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf: Vec<u8> = Vec::new();
            let mut tmp = [0u8; 8192];
            let (head, body_text) = loop {
                let Ok(n) = s.read(&mut tmp) else { break (String::new(), String::new()) };
                if n == 0 {
                    break (String::new(), String::new());
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                    let len = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + len {
                        let body = String::from_utf8_lossy(&buf[pos + 4..pos + 4 + len]).to_string();
                        break (head, body);
                    }
                }
            };
            seen_bg.lock().unwrap().push(format!("{head}\n\n{body_text}"));
            let wants_stream = body_text.contains("\"stream\":true") || body_text.contains("\"stream\": true");
            let (ctype, body) = if wants_stream {
                (
                    "text/event-stream",
                    concat!(
                        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"pong\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n",
                        "data: [DONE]\n\n"
                    ),
                )
            } else {
                (
                    "application/json",
                    "{\"id\":\"x\",\"object\":\"chat.completion\",\"choices\":[{\"index\":0,\"message\":{\"role\":\"assistant\",\"content\":\"pong\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}",
                )
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(reply.as_bytes());
            let _ = s.flush();
        }
    });
    (format!("http://{addr}/v1"), seen)
}

/// settings set api-key must update the ACTIVE PROFILE even when the legacy
/// [model] base_url is stale, and the next CLI request must carry the new key.
#[test]
fn settings_set_api_key_updates_active_profile_and_chat_sends_new_key() {
    let home = root("settings-ask");
    let (base, seen) = spawn_model_mock();
    // Legacy [model] endpoint is a different/stale URL; the profile owns the
    // real one. The old code only copied the key to the profile when both
    // endpoints matched, so the runtime kept the old key.
    write_config(&home, "http://127.0.0.1:9/v1", &base);
    seed_secret(&home, "model", "sk-old-key-7IdY");
    seed_secret(&home, "profile:deepseek-flash", "sk-old-key-7IdY");

    let set = run_in(&home, &["settings", "set", "api-key", "sk-new-key-914e"]);
    assert!(set.status.success(), "settings set api-key failed: {}", combined(&set));
    assert_eq!(
        read_secret(&home, "profile:deepseek-flash").as_deref(),
        Some("sk-new-key-914e"),
        "the active profile slot must hold the new key"
    );
    assert_eq!(
        read_secret(&home, "model").as_deref(),
        Some("sk-new-key-914e"),
        "the legacy slot must be synchronised, not left on the old key"
    );

    let ask = run_in(
        &home,
        &["ask", "Reply with exactly: pong", "--profile", "deepseek-flash", "--steps", "1"],
    );
    let out = combined(&ask);
    let requests = seen.lock().unwrap().clone();
    let lowered: Vec<String> = requests.iter().map(|r| r.to_ascii_lowercase()).collect();
    assert!(
        lowered
            .iter()
            .any(|r| r.contains("authorization: bearer sk-new-key-914e")),
        "chat request must send the new key; ask output: {out}\nseen: {requests:?}"
    );
    assert!(
        lowered.iter().all(|r| !r.contains("sk-old-key-7idY")),
        "old key must not be sent; seen: {requests:?}"
    );
    assert!(ask.status.success(), "close ask failed: {out}");
    assert!(out.contains("pong"), "expected the model reply, got: {out}");
    let _ = std::fs::remove_dir_all(&home);
}

/// models use must mirror the profile's reference into [model], replacing the
/// stale keyring:model ref instead of keeping it.
#[test]
fn models_use_mirrors_profile_reference_and_new_key() {
    let home = root("models-use");
    let base = "http://127.0.0.1:9/v1";
    write_config(&home, base, base);
    seed_secret(&home, "model", "sk-old-key-7IdY");
    seed_secret(&home, "profile:deepseek-flash", "sk-new-key-914e");

    let o = run_in(&home, &["models", "use", "deepseek-flash"]);
    assert!(o.status.success(), "models use failed: {}", combined(&o));
    let raw = raw_config(&home);
    let model_section = raw.split("[[profiles]]").next().unwrap_or(&raw);
    assert!(
        model_section.contains("api_key_ref = \"keyring:profile:deepseek-flash\""),
        "[model] must point at the profile slot after use:\n{raw}"
    );
    assert!(
        !model_section.contains("keyring:model"),
        "the stale keyring:model reference must be gone:\n{raw}"
    );
    // A fresh CLI process resolving the config must see the new key's tail,
    // never the old legacy slot's.
    let show = run_in(&home, &["settings", "show", "--json"]);
    assert!(show.status.success(), "settings show failed: {}", combined(&show));
    let out = combined(&show);
    assert!(out.contains("14e") || out.contains("914e"), "resolved key should be the new one: {out}");
    assert!(!out.contains("IdY"), "old legacy key leaked back: {out}");
    assert_eq!(
        read_secret(&home, "profile:deepseek-flash").as_deref(),
        Some("sk-new-key-914e")
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// models add with a blank key must never inherit the legacy [model] key.
#[test]
fn models_add_blank_key_does_not_inherit_legacy_model_key() {
    let home = root("models-add");
    let base = "http://127.0.0.1:9/v1";
    write_model_only_config(&home, base);
    seed_secret(&home, "model", "sk-legacy-7IdY");

    let o = run_in(
        &home,
        &[
            "models",
            "add",
            "--name",
            "fresh",
            "--base-url",
            base,
            "--model",
            "deepseek-flash",
            "--activate",
        ],
    );
    assert!(o.status.success(), "models add failed: {}", combined(&o));
    assert!(
        read_secret(&home, "profile:fresh").is_none(),
        "a blank-key add must not copy the legacy [model] key into the new profile"
    );
    let raw = raw_config(&home);
    let profiles_part = raw.split("[[profiles]]").nth(1).unwrap_or("");
    assert!(
        !profiles_part.contains("sk-legacy-7IdY"),
        "legacy key must not appear in the new profile:\n{raw}"
    );
    assert!(
        !raw.contains("keyring:model"),
        "activating the keyless profile must clear the stale legacy reference:\n{raw}"
    );
    let _ = std::fs::remove_dir_all(&home);
}
