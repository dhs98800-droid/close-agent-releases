//! v4.0.2 — CLI parity for per-model video/audio declarations.
//!
//! The CLI must use the same names and the same persistence as the GUI model
//! page: models add --vision/--video/--audio and settings show/set
//! vision|video|audio.

use std::path::PathBuf;
use std::process::{Command, Output};

fn run_in(root: &PathBuf, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_close"))
        .args(args)
        .env("CLOSE_CODE_DATA_DIR", root)
        .env("CLOSE_CODE_HOME", root)
        .env("NO_COLOR", "1")
        .output()
        .expect("the close binary must run")
}

fn root(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "close-cli-v402-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

#[test]
fn models_add_help_names_video_and_audio_and_persists_them() {
    let dir = root("add");
    let help = run_in(&dir, &["models", "add", "--help"]);
    assert!(help.status.success(), "{}", stderr(&help));
    let h = stdout(&help);
    assert!(h.contains("--video"), "models add help missing --video: {h}");
    assert!(h.contains("--audio"), "models add help missing --audio: {h}");

    let add = run_in(
        &dir,
        &[
            "models",
            "add",
            "--name",
            "av",
            "--base-url",
            "http://127.0.0.1:11434/v1",
            "--model",
            "local-av",
            "--vision",
            "--video",
            "--audio",
            "--activate",
        ],
    );
    assert!(add.status.success(), "models add failed: {}", stderr(&add));
    let cfg_path = dir.join("config.toml");
    let raw = std::fs::read_to_string(&cfg_path).expect("config.toml written");
    assert!(raw.contains("vision = true"), "{raw}");
    assert!(raw.contains("video = true"), "{raw}");
    assert!(raw.contains("audio = true"), "{raw}");

    let list = run_in(&dir, &["models", "list"]);
    assert!(list.status.success(), "{}", stderr(&list));
    let l = stdout(&list);
    for col in ["VISION", "VIDEO", "AUDIO"] {
        assert!(l.contains(col), "models list missing {col}: {l}");
    }

    let show = run_in(&dir, &["settings", "show", "--json"]);
    assert!(show.status.success(), "{}", stderr(&show));
    let j: serde_json::Value = serde_json::from_str(&stdout(&show)).expect("settings json");
    assert_eq!(j["vision"], "on", "{j}");
    assert_eq!(j["video"], "on", "{j}");
    assert_eq!(j["audio"], "on", "{j}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn settings_set_video_audio_matches_gui_semantics_and_validation() {
    let dir = root("settings");
    let add = run_in(
        &dir,
        &[
            "models",
            "add",
            "--name",
            "av2",
            "--base-url",
            "http://127.0.0.1:11434/v1",
            "--model",
            "local-av2",
            "--video",
            "--activate",
        ],
    );
    assert!(add.status.success(), "{}", stderr(&add));

    let off = run_in(&dir, &["settings", "set", "video", "off"]);
    assert!(off.status.success(), "{}", stderr(&off));
    let on = run_in(&dir, &["settings", "set", "audio", "on"]);
    assert!(on.status.success(), "{}", stderr(&on));

    let show = run_in(&dir, &["settings", "show", "--json"]);
    let j: serde_json::Value = serde_json::from_str(&stdout(&show)).expect("settings json");
    assert_eq!(j["vision"], "off", "{j}");
    assert_eq!(j["video"], "off", "{j}");
    assert_eq!(j["audio"], "on", "{j}");

    // Both [model] and the active profile were updated (same as GUI save).
    let raw = std::fs::read_to_string(dir.join("config.toml")).unwrap();
    assert!(raw.contains("video_enabled = false"), "{raw}");
    assert!(raw.contains("audio_enabled = true"), "{raw}");
    assert!(raw.contains("video = false"), "{raw}");
    assert!(raw.contains("audio = true"), "{raw}");

    let bad = run_in(&dir, &["settings", "set", "video", "maybe"]);
    assert!(!bad.status.success(), "invalid value must fail");
    let msg = format!("{}{}", stdout(&bad), stderr(&bad));
    assert!(msg.contains("video must be on | off"), "{msg}");
    let _ = std::fs::remove_dir_all(&dir);
}
