//! v4.0.0 QA (F5) — CLI `close export` content parity.
//!
//! The GUI route calls the same `export_session` + `render` pair; this test
//! pins the CLI half end-to-end in an isolated data directory and proves the
//! JSON and Markdown payloads match the library render byte for byte.

use std::path::PathBuf;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_close")
}

struct Env {
    _dir: tempfile::TempDir,
    data: PathBuf,
    home: PathBuf,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    Env { _dir: dir, data, home }
}

fn run(e: &Env, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(bin())
        .args(args)
        .env("CLOSE_CODE_DATA_DIR", &e.data)
        .env("CLOSE_CODE_HOME", &e.home)
        .env("NO_COLOR", "1")
        .output()
        .expect("spawn close");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn cli_export_json_and_md_match_the_shared_render() {
    let e = env();
    {
        let db = close_gui::db::Db::open_at(&e.data.join("close.db")).unwrap();
        db.create_session("s-export", "CLI export", "2026-01-01T00:00:00Z").unwrap();
        db.add_message("s-export", "user", "hello export", None, "2026-01-01T00:00:01Z").unwrap();
        let tcs = serde_json::json!([{ "name": "read_file", "status": "ok", "output_truncated": "args={} | 3ms" }]);
        db.add_message("s-export", "assistant", "hi back", Some(&tcs), "2026-01-01T00:00:02Z").unwrap();
    }

    let (ok, json_out, stderr) = run(&e, &["export", "--session", "s-export", "--format", "json"]);
    assert!(ok, "close export json failed: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&json_out).expect("export json parses");
    assert_eq!(parsed["schema"], "close.session-export/1");
    assert_eq!(parsed["session"]["id"], "s-export");
    assert_eq!(parsed["session"]["title"], "CLI export");
    assert_eq!(parsed["messages"].as_array().unwrap().len(), 2);

    let db = close_gui::db::Db::open_at(&e.data.join("close.db")).unwrap();
    let bundle = close_gui::export::export_session(&db, "s-export").unwrap();
    assert_eq!(
        json_out.trim_end(),
        close_gui::export::render(&bundle, "json").unwrap(),
        "CLI json export must equal the shared renderer output"
    );

    let (ok, md_out, stderr) = run(&e, &["export", "--session", "s-export", "--format", "md"]);
    assert!(ok, "close export md failed: {stderr}");
    assert!(md_out.starts_with("# Session export — CLI export"), "{md_out}");
    assert!(md_out.contains("hello export") && md_out.contains("hi back"));
    let expected_md = close_gui::export::render(&bundle, "md").unwrap();
    let expected_md = expected_md.trim_end().to_string();
    let got_md = md_out.trim_end();
    if got_md != expected_md {
        let byte = got_md.bytes().zip(expected_md.bytes()).position(|(a, b)| a != b);
        panic!(
            "CLI md export must equal the shared renderer output; len {} vs {}, first diff at {:?}\nGOT tail: {:?}\nEXP tail: {:?}",
            got_md.len(),
            expected_md.len(),
            byte,
            &got_md[got_md.len().saturating_sub(120)..],
            &expected_md[expected_md.len().saturating_sub(120)..]
        );
    }
}
