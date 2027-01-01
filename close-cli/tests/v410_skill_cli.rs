//! v4.1.0 — CLI visibility for skill routing metadata.
//!
//! Runs the real close binary against a throwaway config/data root and a
//! project-local skill pack, checking that list/show/match surface triggers,
//! when_to_use and the active routing settings.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("close-cli-v410-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn clean(cmd: &mut Command) -> &mut Command {
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY",
        "CLOSE_OPENAI_API_KEY", "CLOSE_THEME", "CLOSE_CODE_TOOLS_DIR", "CLOSE_PLUGIN_DIR",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("NO_COLOR", "1")
}

fn run_in(home: &Path, data: &Path, cwd: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    clean(&mut cmd);
    cmd.args(args)
        .current_dir(cwd)
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .output()
        .expect("the close binary must run")
}

fn out_text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn skill_list_show_and_match_expose_routing_metadata() {
    let base = unique_dir("meta");
    let home = base.join("home");
    let data = base.join("data");
    let ws = base.join("ws");
    let pack = ws.join(".close").join("skills").join("review-pack");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(
        pack.join("SKILL.md"),
        "---\nname: review-pack\ndescription: Review a code change for concrete defects.\nwhen_to_use: the user asks for a code review\ntriggers: review, diff, \u{4ee3}\u{7801}\u{5ba1}\u{67e5}\ntags: review\n---\n\n# Review Procedure\nRead the diff first.\n",
    )
    .unwrap();

    let list = run_in(&home, &data, &ws, &["skill", "list"]);
    let text = out_text(&list);
    assert!(list.status.success(), "skill list failed: {text}");
    assert!(text.contains("review-pack"), "pack name missing: {text}");
    assert!(text.contains("use when: the user asks for a code review"), "{text}");
    assert!(text.contains("triggers: review, diff, \u{4ee3}\u{7801}\u{5ba1}\u{67e5}"), "triggers missing: {text}");
    assert!(text.contains("tags: review"), "{text}");
    assert!(text.contains("auto-routing: mode=hint threshold=1.5"), "routing config missing: {text}");

    let show = run_in(&home, &data, &ws, &["skill", "show", "review-pack"]);
    let text = out_text(&show);
    assert!(show.status.success(), "skill show failed: {text}");
    assert!(text.contains("skill: review-pack"), "{text}");
    assert!(text.contains("triggers: review, diff, \u{4ee3}\u{7801}\u{5ba1}\u{67e5}"), "{text}");
    assert!(text.contains("# Review Procedure"), "{text}");

    let hit = run_in(&home, &data, &ws, &["skill", "match", "\u{4ee3}\u{7801}\u{5ba1}\u{67e5}", "\u{8fd9}\u{6bb5}\u{4ee3}\u{7801}"]);
    let text = out_text(&hit);
    assert!(hit.status.success(), "skill match failed: {text}");
    assert!(text.contains("review-pack"), "Chinese match must find the pack: {text}");
    assert!(text.contains("score"), "match must show a relevance score: {text}");
    assert!(text.contains("trigger"), "match must explain the reason: {text}");

    let miss = run_in(&home, &data, &ws, &["skill", "match", "hello", "weather", "tomorrow"]);
    let text = out_text(&miss);
    assert!(miss.status.success(), "skill match (no hit) must still exit 0: {text}");
    assert!(text.contains("no installed skill matches"), "{text}");
    assert!(!text.contains("review-pack"), "unrelated input must not list the pack as a hit: {text}");

    let ok = run_in(&home, &data, &ws, &["skill", "validate", pack.to_str().unwrap()]);
    let text = out_text(&ok);
    assert!(ok.status.success(), "validate with triggers/tags must pass: {text}");
    assert!(text.contains("ok    review-pack"), "{text}");
    assert!(text.contains("1 ok, 0 failed"), "{text}");
}
