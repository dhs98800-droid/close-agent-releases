//! v4.2.0 — CLI parity with the GUI Settings panel.
//!
//! Every setting the Settings drawer can write, every model edit the Models
//! panel can make, and every Settings-panel operation that used to be GUI-only
//! (vendor presets, image endpoint, command permission rules, outbound network
//! view, persisted-tool list/delete, keyring migrate/retry, update
//! status/download/cancel, Close new/status/cancel) is driven through the REAL
//! binary against a throwaway data root. No test can touch ~/.close-code.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

fn root(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!(
        "close-v420-parity-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run_in(dir: &Path, args: &[&str]) -> Output {
    let tools_dir = dir.join("tools");
    std::fs::create_dir_all(&tools_dir).ok();
    Command::new(env!("CARGO_BIN_EXE_close"))
        .args(args)
        .current_dir(dir)
        .env("CLOSE_CODE_DATA_DIR", dir)
        .env("CLOSE_CODE_HOME", dir)
        .env("CLOSE_CODE_TOOLS_DIR", &tools_dir)
        .env("CLOSE_CODE_KEYRING", "memory")
        .env("NO_COLOR", "1")
        .env_remove("CLOSE_PERMISSION_ALLOW")
        .env_remove("CLOSE_PERMISSION_DENY")
        .output()
        .expect("the close binary must run")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}
fn combined(o: &Output) -> String {
    format!("{}{}", stdout(o), stderr(o))
}
fn show_json(dir: &Path) -> serde_json::Value {
    let o = run_in(dir, &["settings", "show", "--json"]);
    assert!(o.status.success(), "settings show failed: {}", stderr(&o));
    serde_json::from_str(&stdout(&o)).expect("settings show --json")
}
fn set_ok(dir: &Path, key: &str, value: &str) -> serde_json::Value {
    let o = run_in(dir, &["settings", "set", key, value]);
    assert!(
        o.status.success(),
        "settings set {key} {value:?} failed: {}",
        combined(&o)
    );
    show_json(dir)
}
fn set_err(dir: &Path, key: &str, value: &str, needle: &str) -> String {
    let o = if value.starts_with('-') {
        run_in(dir, &["settings", "set", "--", key, value])
    } else {
        run_in(dir, &["settings", "set", key, value])
    };
    assert!(!o.status.success(), "settings set {key} {value:?} must fail");
    let msg = combined(&o);
    assert!(
        msg.to_lowercase().contains(&needle.to_lowercase()),
        "error for {key}={value:?} should mention {needle:?}: {msg}"
    );
    msg
}

#[test]
fn settings_show_exposes_every_gui_settings_field() {
    let dir = root("show-fields");
    let j = show_json(&dir);
    for key in [
        "model", "profile", "base-url", "api-key", "wire", "context", "max-tokens",
        "vision", "video", "audio", "thinking", "effort", "autonomy", "trust-mode",
        "sandbox", "intercept", "approval-policy", "approval-timeout", "judge-enabled",
        "judge-timeout-ms", "max-turn-secs", "confirm-timeout", "max-steps", "theme",
        "sounds", "todo-fab", "workspace", "allowed-dirs", "allowlist", "python-path",
        "cap-cloud", "cap-local", "search-endpoint", "search-provider", "search-key",
        "search-url", "search-endpoints", "net-mode", "net-allow",
        "auto-update", "update-check-hours", "update-source", "update-pubkey",
    ] {
        assert!(j.get(key).is_some(), "settings show is missing GUI field {key}: {j}");
    }
    assert_eq!(j["intercept"], "auto", "empty intercept is the GUI's 'follow sandbox'");
    assert_eq!(j["net-mode"], "log");
    assert_eq!(j["approval-policy"], "ask");
}

#[test]
fn every_new_settings_key_round_trips_like_the_panel() {
    let dir = root("roundtrip");

    let j = set_ok(&dir, "base-url", "http://127.0.0.1:9999/v1");
    assert_eq!(j["base-url"], "http://127.0.0.1:9999/v1");
    let j = set_ok(&dir, "api-key", "sk-abcdef1234567890");
    assert!(!j["api-key"].as_str().unwrap().contains("abcdef1234567890"), "the key must never be echoed: {j}");
    assert!(j["api-key"].as_str().unwrap().contains("****"), "masked form expected: {j}");

    let j = set_ok(&dir, "autonomy", "full");
    assert_eq!(j["autonomy"], "full");
    let j = set_ok(&dir, "trust-mode", "on");
    assert_eq!(j["trust-mode"], "on");
    let j = set_ok(&dir, "theme", "dark");
    assert_eq!(j["theme"], "dark");
    let j = set_ok(&dir, "theme", "auto");
    assert_eq!(j["theme"], "auto");
    let j = set_ok(&dir, "intercept", "auto");
    assert_eq!(j["intercept"], "auto");
    let j = set_ok(&dir, "approval-policy", "never");
    assert_eq!(j["approval-policy"], "never");
    let j = set_ok(&dir, "judge-enabled", "off");
    assert_eq!(j["judge-enabled"], "off");
    let j = set_ok(&dir, "judge-timeout-ms", "3500ms");
    assert_eq!(j["judge-timeout-ms"], "3500ms");
    let j = set_ok(&dir, "confirm-timeout", "45s");
    assert_eq!(j["confirm-timeout"], "45s");
    let j = set_ok(&dir, "max-steps", "0");
    assert_eq!(j["max-steps"], "default", "0 means unlimited, same as the GUI blank field");
    let j = set_ok(&dir, "max-steps", "12");
    assert_eq!(j["max-steps"], "12");
    let j = set_ok(&dir, "python-path", "/usr/bin/python3");
    assert_eq!(j["python-path"], "/usr/bin/python3");
    let j = set_ok(&dir, "python-path", "auto");
    assert_eq!(j["python-path"], "auto");
    let j = set_ok(&dir, "cap-cloud", "64");
    assert_eq!(j["cap-cloud"], "64");
    let j = set_ok(&dir, "cap-cloud", "unlimited");
    assert_eq!(j["cap-cloud"], "unlimited");
    let j = set_ok(&dir, "cap-local", "auto");
    assert_eq!(j["cap-local"], "auto");
    let j = set_ok(&dir, "search-endpoint", "https://search.example/?q={query}");
    assert_eq!(j["search-endpoint"], "https://search.example/?q={query}");
    let j = set_ok(&dir, "search-provider", "brave");
    assert_eq!(j["search-provider"], "brave");
    let j = set_ok(&dir, "search-key", "sk-search-secret-123456");
    assert!(j["search-key"].as_str().unwrap().contains("****"), "{j}");
    assert!(!j["search-key"].as_str().unwrap().contains("search-secret"), "{j}");
    let j = set_ok(&dir, "search-url", "https://searx.example/search");
    assert_eq!(j["search-url"], "https://searx.example/search");
    let j = set_ok(&dir, "search-endpoints", "https://a.example/s, https://b.example/s");
    assert_eq!(j["search-endpoints"], "https://a.example/s, https://b.example/s");
    let j = set_ok(&dir, "net-mode", "strict");
    assert_eq!(j["net-mode"], "strict");
    let j = set_ok(&dir, "net-allow", "example.com, *.internal.example.org");
    assert_eq!(j["net-allow"], "example.com, *.internal.example.org");

    let ws = dir.join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    let j = set_ok(&dir, "workspace", ws.to_str().unwrap());
    assert_eq!(
        j["workspace"].as_str().unwrap(),
        ws.canonicalize().unwrap().to_string_lossy()
    );

    // Clearing works the way the panel's blank fields do.
    let j = set_ok(&dir, "workspace", "none");
    assert_eq!(j["workspace"], "none");
    let j = set_ok(&dir, "net-allow", "none");
    assert_eq!(j["net-allow"], "none");
    let j = set_ok(&dir, "search-endpoints", "none");
    assert_eq!(j["search-endpoints"], "none");
    let j = set_ok(&dir, "search-endpoint", "none");
    assert_eq!(j["search-endpoint"], "none");

    // Every refusal names the rule and leaves the stored value alone.
    set_err(&dir, "theme", "neon", "theme must be");
    set_err(&dir, "autonomy", "loose", "autonomy must be");
    set_err(&dir, "approval-policy", "sometimes", "approval-policy must be");
    set_err(&dir, "intercept", "maybe", "intercept must be");
    set_err(&dir, "judge-timeout-ms", "-1", "negative");
    set_err(&dir, "judge-timeout-ms", "abc", "milliseconds");
    set_err(&dir, "judge-timeout-ms", "70000", "60000");
    set_err(&dir, "net-mode", "paranoid", "net-mode must be");
    set_err(&dir, "search-provider", "nope", "search-provider must be");
    set_err(&dir, "api-key", "sk-****abcd", "masked");
    set_err(&dir, "workspace", "/definitely/not/here", "existing directory");
    set_err(&dir, "workspace", "/", "root");
    let stored = show_json(&dir);
    assert_eq!(stored["net-mode"], "strict");
    assert_eq!(stored["approval-policy"], "never");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn settings_model_wire_and_capabilities_sync_the_active_profile() {
    let dir = root("profile-sync");
    let add = run_in(
        &dir,
        &[
            "models", "add", "--name", "work", "--base-url", "http://127.0.0.1:11434/v1",
            "--model", "local-a", "--wire", "openai", "--activate",
        ],
    );
    assert!(add.status.success(), "{}", combined(&add));
    assert_eq!(show_json(&dir)["profile"], "work");

    let j = set_ok(&dir, "model", "local-b");
    assert_eq!(j["model"], "local-b");
    assert_eq!(j["profile"], "work", "setting the model must keep the active profile active");
    let j = set_ok(&dir, "base-url", "http://127.0.0.1:8080/v1");
    assert_eq!(j["base-url"], "http://127.0.0.1:8080/v1");
    let j = set_ok(&dir, "wire", "anthropic");
    assert_eq!(j["wire"], "anthropic");
    let j = set_ok(&dir, "vision", "on");
    assert_eq!(j["vision"], "on");

    let raw = std::fs::read_to_string(dir.join("config.toml")).unwrap();
    assert!(raw.contains("local-b"), "profile model synced: {raw}");
    assert!(raw.contains("http://127.0.0.1:8080/v1"), "profile base_url synced: {raw}");
    assert!(raw.contains("anthropic"), "profile wire synced: {raw}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn models_edit_matches_the_gui_model_page() {
    let dir = root("models-edit");
    let add = run_in(
        &dir,
        &[
            "models", "add", "--name", "m1", "--base-url", "http://127.0.0.1:11434/v1",
            "--model", "local-1", "--vision", "--activate",
        ],
    );
    assert!(add.status.success(), "{}", combined(&add));

    let help = run_in(&dir, &["models", "edit", "--help"]);
    assert!(help.status.success(), "{}", stderr(&help));
    let h = stdout(&help);
    for flag in ["--vision", "--video", "--audio", "--base-url", "--context"] {
        assert!(h.contains(flag), "models edit help missing {flag}: {h}");
    }

    let edit = run_in(
        &dir,
        &[
            "models", "edit", "m1", "--model", "local-2", "--base-url",
            "http://127.0.0.1:8080/v1", "--context", "32000", "--vision", "off",
            "--video", "on", "--audio",
        ],
    );
    assert!(edit.status.success(), "{}", combined(&edit));
    let j = show_json(&dir);
    assert_eq!(j["model"], "local-2");
    assert_eq!(j["base-url"], "http://127.0.0.1:8080/v1");
    assert_eq!(j["context"], "32000");
    assert_eq!(j["vision"], "off");
    assert_eq!(j["video"], "on");
    assert_eq!(j["audio"], "on");
    assert_eq!(j["profile"], "m1");

    let bad = run_in(&dir, &["models", "edit", "m1", "--vision", "maybe"]);
    assert!(!bad.status.success());
    assert!(combined(&bad).to_lowercase().contains("vision"));
    let masked = run_in(&dir, &["models", "edit", "m1", "--api-key", "sk-****abcd"]);
    assert!(!masked.status.success());
    assert!(combined(&masked).contains("masked"));
    let missing = run_in(&dir, &["models", "edit", "nope", "--vision", "on"]);
    assert!(!missing.status.success());
    assert!(combined(&missing).contains("no profile named"));
    let empty = run_in(&dir, &["models", "edit", "m1"]);
    assert!(!empty.status.success());
    assert!(combined(&empty).contains("nothing to change"));

    let rm = run_in(&dir, &["models", "remove", "m1"]);
    assert!(rm.status.success(), "{}", combined(&rm));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn vendor_presets_can_be_added_listed_and_deleted_like_the_gui() {
    let dir = root("vendor");
    let list = run_in(&dir, &["vendor", "list", "--json"]);
    assert!(list.status.success(), "{}", combined(&list));
    let v: serde_json::Value = serde_json::from_str(&stdout(&list)).unwrap();
    assert!(v["vendors"].is_array() && v["wire_options"].is_array(), "{v}");
    let before = v["vendors"].as_array().unwrap().len();

    let add = run_in(
        &dir,
        &[
            "vendor", "set", "--id", "acme", "--label", "Acme AI", "--hosts",
            "api.acme.example/v1, acme.internal", "--kind", "relay", "--wire", "openai",
            "--wire-api", "openai", "--path-prefix", "/api/v1", "--self-managed",
            "--default-effort", "high", "--efforts", "low, high", "--context", "64000",
            "--vision",
        ],
    );
    assert!(add.status.success(), "{}", combined(&add));
    let list = run_in(&dir, &["vendor", "list", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&stdout(&list)).unwrap();
    assert_eq!(v["vendors"].as_array().unwrap().len(), before + 1, "{v}");
    let acme = v["vendors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "acme")
        .expect("acme preset listed");
    assert_eq!(acme["label"], "Acme AI");
    assert_eq!(acme["custom"], true);
    assert_eq!(acme["wire_api"], "openai");
    assert_eq!(acme["path_prefix"], "/api/v1");
    assert_eq!(acme["self_managed"], true);
    assert_eq!(acme["context_window"], 64000);
    assert_eq!(acme["vision"], true);

    // Update keeps unspecified fields (the form posts the whole preset; the CLI
    // starts from the stored preset).
    let upd = run_in(&dir, &["vendor", "set", "--id", "acme", "--label", "Acme Two"]);
    assert!(upd.status.success(), "{}", combined(&upd));
    let v: serde_json::Value = serde_json::from_str(&stdout(&run_in(&dir, &["vendor", "list", "--json"]))).unwrap();
    let acme = v["vendors"].as_array().unwrap().iter().find(|e| e["id"] == "acme").unwrap();
    assert_eq!(acme["label"], "Acme Two");
    assert_eq!(acme["path_prefix"], "/api/v1", "unchanged field kept");

    // A profile that relied on the preset keeps its dialect after deletion.
    let add_model = run_in(
        &dir,
        &[
            "models", "add", "--name", "via-acme", "--vendor", "acme", "--base-url",
            "https://api.acme.example/v1", "--model", "acme-1",
        ],
    );
    assert!(add_model.status.success(), "{}", combined(&add_model));
    let del = run_in(&dir, &["vendor", "delete", "acme", "--json"]);
    assert!(del.status.success(), "{}", combined(&del));
    let d: serde_json::Value = serde_json::from_str(&stdout(&del)).unwrap();
    assert_eq!(d["detached_profiles"], 1, "{d}");
    let raw = std::fs::read_to_string(dir.join("config.toml")).unwrap();
    assert!(raw.contains("thinking_wire"), "profile dialect pinned: {raw}");

    let bad_id = run_in(&dir, &["vendor", "set", "--id", "Bad Id!", "--label", "x"]);
    assert!(!bad_id.status.success());
    assert!(combined(&bad_id).contains("id must start"));
    let reserved = run_in(&dir, &["vendor", "set", "--id", "custom", "--label", "x"]);
    assert!(!reserved.status.success());
    assert!(combined(&reserved).contains("reserved"));
    let gone = run_in(&dir, &["vendor", "delete", "acme"]);
    assert!(!gone.status.success());
    assert!(combined(&gone).contains("not found"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn image_settings_and_test_match_the_image_pane() {
    let dir = root("image");
    let show = run_in(&dir, &["image", "show", "--json"]);
    assert!(show.status.success(), "{}", combined(&show));
    let j: serde_json::Value = serde_json::from_str(&stdout(&show)).unwrap();
    assert_eq!(j["configured"], false);
    assert_eq!(j["has_key"], false);

    let test = run_in(&dir, &["image", "test"]);
    assert!(!test.status.success(), "unconfigured image test must fail");
    assert!(combined(&test).contains("not configured"));

    let set = run_in(
        &dir,
        &[
            "image", "set", "--base-url", "http://127.0.0.1:9/v1", "--model", "img-1",
            "--size", "512x512", "--api-key", "sk-image-secret-98765",
        ],
    );
    assert!(set.status.success(), "{}", combined(&set));
    assert!(!combined(&set).contains("sk-image-secret-98765"), "secret must not be echoed");
    let j: serde_json::Value = serde_json::from_str(&stdout(&run_in(&dir, &["image", "show", "--json"]))).unwrap();
    assert_eq!(j["configured"], true);
    assert_eq!(j["has_key"], true);
    assert_eq!(j["model"], "img-1");
    assert_eq!(j["size"], "512x512");
    assert!(j.get("api_key").is_none(), "the key is never returned: {j}");

    let masked = run_in(&dir, &["image", "set", "--api-key", "sk-****abcd"]);
    assert!(!masked.status.success());
    assert!(combined(&masked).contains("masked"));
    let nothing = run_in(&dir, &["image", "set"]);
    assert!(!nothing.status.success());
    assert!(combined(&nothing).contains("nothing to change"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn permission_rules_round_trip_and_validate_like_the_pane() {
    let dir = root("perm-rules");
    let empty = run_in(&dir, &["permission", "rules", "list", "--json"]);
    assert!(empty.status.success(), "{}", combined(&empty));
    let j: serde_json::Value = serde_json::from_str(&stdout(&empty)).unwrap();
    assert_eq!(j["allow"], serde_json::json!([]));
    assert_eq!(j["deny"], serde_json::json!([]));
    assert_eq!(j["restart_required"], true);
    assert_eq!(j["deny_wins"], true);

    let set = run_in(
        &dir,
        &[
            "permission", "rules", "set", "--allow", "cargo test", "--allow", "cargo   build",
            "--deny", "rm -rf", "--json",
        ],
    );
    assert!(set.status.success(), "{}", combined(&set));
    let j: serde_json::Value = serde_json::from_str(&stdout(&set)).unwrap();
    assert_eq!(j["allow"], serde_json::json!(["cargo test", "cargo build"]));
    assert_eq!(j["deny"], serde_json::json!(["rm -rf"]));
    let file = dir.join("permission-rules.json");
    let disk: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(disk["deny"][0], "rm -rf");

    // Whole-table write: an omitted column is cleared (same as PUT).
    let set2 = run_in(&dir, &["permission", "rules", "set", "--allow", "git status"]);
    assert!(set2.status.success(), "{}", combined(&set2));
    let list = run_in(&dir, &["permission", "rules", "list", "--json"]);
    let j: serde_json::Value = serde_json::from_str(&stdout(&list)).unwrap();
    assert_eq!(j["allow"], serde_json::json!(["git status"]));
    assert_eq!(j["deny"], serde_json::json!([]));

    for (args, needle) in [
        (vec!["permission", "rules", "set", "--allow", "cargo;rm"], "';'"),
        (vec!["permission", "rules", "set", "--allow", "  "], "empty rule"),
        (vec!["permission", "rules", "set", "--allow", "cargo", "--allow", "cargo"], "duplicated"),
    ] {
        let o = run_in(&dir, &args);
        assert!(!o.status.success(), "{args:?} must be refused");
        assert!(combined(&o).contains(needle), "{args:?}: {}", combined(&o));
    }
    let long = "x".repeat(201);
    let o = run_in(&dir, &["permission", "rules", "set", "--deny", &long]);
    assert!(!o.status.success());
    assert!(combined(&o).contains("longer than 200"));
    // A refused write leaves the previous table intact.
    let j: serde_json::Value = serde_json::from_str(&stdout(&run_in(&dir, &["permission", "rules", "list", "--json"]))).unwrap();
    assert_eq!(j["allow"], serde_json::json!(["git status"]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn net_status_and_egress_reflect_the_saved_policy() {
    let dir = root("net");
    let s = run_in(&dir, &["net", "status", "--json"]);
    assert!(s.status.success(), "{}", combined(&s));
    let j: serde_json::Value = serde_json::from_str(&stdout(&s)).unwrap();
    assert_eq!(j["mode"], "log");
    assert!(j["limits"].as_str().unwrap().len() > 10, "{j}");
    assert_eq!(j["allow"], serde_json::json!([]));

    let _ = set_ok(&dir, "net-mode", "strict");
    let _ = set_ok(&dir, "net-allow", "example.com,*.internal.example.org");
    let s = run_in(&dir, &["net", "status", "--json"]);
    let j: serde_json::Value = serde_json::from_str(&stdout(&s)).unwrap();
    assert_eq!(j["mode"], "strict");
    assert_eq!(j["allow"], serde_json::json!(["example.com", "*.internal.example.org"]));

    let e = run_in(&dir, &["net", "egress", "--json"]);
    assert!(e.status.success(), "{}", combined(&e));
    let j: serde_json::Value = serde_json::from_str(&stdout(&e)).unwrap();
    assert!(j["lines"].is_array());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tools_stored_lists_and_deletes_only_files_in_the_tools_dir() {
    let dir = root("tools");
    let tools_dir = dir.join("tools");
    std::fs::create_dir_all(&tools_dir).unwrap();
    std::fs::write(
        tools_dir.join("helper.json"),
        r#"{"name":"helper","status":"active"}"#,
    )
    .unwrap();
    let outside = dir.join("outside.json");
    std::fs::write(&outside, "{}").unwrap();

    let list = run_in(&dir, &["tools", "stored", "--json"]);
    assert!(list.status.success(), "{}", combined(&list));
    let j: serde_json::Value = serde_json::from_str(&stdout(&list)).unwrap();
    assert_eq!(j["quota"], 125);
    let items = j["tools"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{j}");
    assert_eq!(items[0]["name"], "helper");
    assert_eq!(items[0]["status"], "active");

    let bad = run_in(&dir, &["tools", "delete", outside.to_str().unwrap()]);
    assert!(!bad.status.success(), "outside path must be refused");
    assert!(combined(&bad).contains("outside the tools directory"));
    assert!(outside.exists(), "refusal must not delete the file");

    let missing = run_in(&dir, &["tools", "delete", "ghost"]);
    assert!(!missing.status.success());
    assert!(combined(&missing).contains("does not exist"));

    let del = run_in(&dir, &["tools", "delete", "helper"]);
    assert!(del.status.success(), "{}", combined(&del));
    assert!(!tools_dir.join("helper.json").exists());
    let list = run_in(&dir, &["tools", "stored", "--json"]);
    let j: serde_json::Value = serde_json::from_str(&stdout(&list)).unwrap();
    assert_eq!(j["count"], 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn auth_status_lists_key_slots_and_migrate_refuses_the_memory_store() {
    let dir = root("auth");
    let status = run_in(&dir, &["auth", "status", "--json"]);
    assert!(status.status.success(), "{}", combined(&status));
    let j: serde_json::Value = serde_json::from_str(&stdout(&status)).unwrap();
    assert_eq!(j["store_kind"], "memory");
    assert!(j["state"].is_string(), "{j}");
    assert!(j["key_slots"].is_array(), "{j}");
    assert_eq!(j["persistent"], false);

    let migrate = run_in(&dir, &["auth", "migrate"]);
    assert!(!migrate.status.success(), "memory store migration must be refused");
    assert!(
        combined(&migrate).to_lowercase().contains("does not survive"),
        "{}",
        combined(&migrate)
    );
    let retry = run_in(&dir, &["auth", "retry", "--json"]);
    assert!(retry.status.success(), "{}", combined(&retry));
    let j: serde_json::Value = serde_json::from_str(&stdout(&retry)).unwrap();
    assert!(j["state"].is_string(), "{j}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn close_status_prints_task_results_like_the_rail() {
    let dir = root("close-result");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
            let mut buf = [0u8; 8192];
            let n = s.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = head
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let body = if path.starts_with("/api/close/session") {
                r#"{"ok":true,"session_id":"cs-1"}"#.to_string()
            } else if path.starts_with("/api/close/state") {
                r#"{"ok":true,"close":true,"item":{"id":"i1","title":"T","goal":"GOAL-TEXT","status":"done","brief":"BRIEF-LINE","tasks":[{"status":"done","title":"write page","session_id":"s-1","result":"RESULT-MARKER full detail"}]}}"#.to_string()
            } else {
                r#"{"ok":true}"#.to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    write_runtime(&dir, port);
    let o = run_in(&dir, &["close", "--status"]);
    assert!(o.status.success(), "{}", combined(&o));
    let out = stdout(&o);
    assert!(out.contains("RESULT-MARKER full detail"), "task result missing: {out}");
    assert!(out.contains("BRIEF-LINE"), "brief missing: {out}");
    assert!(out.contains("GOAL-TEXT"), "goal missing: {out}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A tiny loopback stand-in for the running app: answers /api/state and the
/// update/close/session routes the CLI calls, and records every request line.
struct MockApp {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
}

fn mock_app() -> MockApp {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
            let mut buf: Vec<u8> = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let Ok(n) = s.read(&mut tmp) else { break };
                if n == 0 {
                    break;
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
                        break;
                    }
                }
            }
            let head = String::from_utf8_lossy(&buf)
                .lines()
                .next()
                .unwrap_or("")
                .to_string();
            let mut parts = head.split_whitespace();
            let method = parts.next().unwrap_or("GET").to_string();
            let path = parts.next().unwrap_or("/").to_string();
            seen_bg.lock().unwrap().push(format!("{method} {path}"));
            let body = if path.starts_with("/api/state") {
                r#"{"ok":true}"#.to_string()
            } else if path.starts_with("/api/update/status") {
                r#"{"ok":true,"state":"idle","version":"9.9.9","platform":"macos-aarch64","enabled":true,"configured":true}"#.to_string()
            } else if path.starts_with("/api/update/download") {
                r#"{"ok":true,"started":true,"platform":"macos-aarch64"}"#.to_string()
            } else if path.starts_with("/api/update/cancel") {
                r#"{"ok":true,"cancelled":true}"#.to_string()
            } else if path.starts_with("/api/close/session") {
                r#"{"ok":true,"session_id":"close-session-1"}"#.to_string()
            } else if path.starts_with("/api/close/state") {
                r#"{"ok":true,"close":true,"item":null}"#.to_string()
            } else if path.contains("/cancel") {
                r#"{"ok":true}"#.to_string()
            } else {
                r#"{"ok":true}"#.to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    MockApp { port, seen }
}

fn write_runtime(dir: &Path, port: u16) {
    std::fs::write(
        dir.join("runtime.json"),
        serde_json::json!({"port": port, "token": "tok-test"}).to_string(),
    )
    .unwrap();
}

#[test]
fn update_status_download_cancel_match_the_update_chip_routes() {
    let dir = root("update-app");
    let app = mock_app();
    write_runtime(&dir, app.port);

    let s = run_in(&dir, &["update", "status", "--json"]);
    assert!(s.status.success(), "{}", combined(&s));
    let j: serde_json::Value = serde_json::from_str(&stdout(&s)).unwrap();
    assert_eq!(j["state"], "idle");
    assert_eq!(j["version"], "9.9.9");
    let s = run_in(&dir, &["update", "status"]);
    assert!(s.status.success(), "{}", combined(&s));
    assert!(stdout(&s).contains("idle") && stdout(&s).contains("9.9.9"));

    let d = run_in(&dir, &["update", "download", "--platform", "macos-aarch64", "--json"]);
    assert!(d.status.success(), "{}", combined(&d));
    let j: serde_json::Value = serde_json::from_str(&stdout(&d)).unwrap();
    assert_eq!(j["started"], true);
    let c = run_in(&dir, &["update", "cancel", "--json"]);
    assert!(c.status.success(), "{}", combined(&c));
    let j: serde_json::Value = serde_json::from_str(&stdout(&c)).unwrap();
    assert_eq!(j["cancelled"], true);

    let seen = app.seen.lock().unwrap().clone();
    assert!(seen.iter().any(|r| r == "GET /api/update/status"), "{seen:?}");
    assert!(seen.iter().any(|r| r == "POST /api/update/download"), "{seen:?}");
    assert!(seen.iter().any(|r| r == "POST /api/update/cancel"), "{seen:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn update_status_without_the_app_explains_why() {
    let dir = root("update-noapp");
    let s = run_in(&dir, &["update", "status"]);
    assert!(!s.status.success());
    let msg = combined(&s).to_lowercase();
    assert!(msg.contains("not running") || msg.contains("runtime.json"), "{msg}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn close_new_status_item_status_cancel_and_session_cancel_reach_the_same_routes() {
    let dir = root("close-app");
    let app = mock_app();
    write_runtime(&dir, app.port);

    // `close --new` asks the server for a fresh conversation (POST ?new=1).
    let c = run_in(&dir, &["close", "--new", "--status"]);
    assert!(c.status.success(), "{}", combined(&c));
    assert!(stdout(&c).contains("close-session-1"), "{}", stdout(&c));
    let seen = app.seen.lock().unwrap().clone();
    assert!(seen.iter().any(|r| r == "POST /api/close/session?new=1"), "{seen:?}");
    assert!(seen.iter().any(|r| r == "GET /api/close/state?session=close-session-1"), "{seen:?}");

    // Item status is a direct DB write (works with the app closed).
    let new = run_in(&dir, &["item", "new", "--title", "Release check", "--goal", "ship 4.2.0"]);
    assert!(new.status.success(), "{}", combined(&new));
    let id = stdout(&new).trim().to_string();
    assert!(!id.is_empty());
    let st = run_in(&dir, &["item", "status", &id, "done"]);
    assert!(st.status.success(), "{}", combined(&st));
    let show = run_in(&dir, &["item", "show", &id, "--json"]);
    let j: serde_json::Value = serde_json::from_str(&stdout(&show)).unwrap();
    let detail = j.get("item").unwrap_or(&j);
    assert_eq!(detail["status"], "done", "{j}");
    let bad = run_in(&dir, &["item", "status", &id, "nonsense"]);
    assert!(!bad.status.success());
    assert!(combined(&bad).contains("unknown item status"));
    let ghost = run_in(&dir, &["item", "status", "nonexistent-item", "done"]);
    assert!(!ghost.status.success());

    // Cancel goes through the running app's item-scoped route.
    let cancel = run_in(&dir, &["item", "cancel", &id, "worker-sess-9"]);
    assert!(cancel.status.success(), "{}", combined(&cancel));
    let seen = app.seen.lock().unwrap().clone();
    assert!(
        seen.iter().any(|r| r == &format!("POST /api/items/{id}/tasks/worker-sess-9/cancel")),
        "{seen:?}"
    );

    // Session cancel resolves the id against the DB, then calls the route.
    let created = run_in(&dir, &["session", "new", "--title", "cancel me"]);
    assert!(created.status.success(), "{}", combined(&created));
    let list = run_in(&dir, &["session", "list", "--json"]);
    let sessions: serde_json::Value = serde_json::from_str(&stdout(&list)).unwrap();
    let sid = sessions
        .as_array()
        .and_then(|a| a.first())
        .and_then(|s| s["id"].as_str())
        .expect("a created session")
        .to_string();
    let prefix: String = sid.chars().take(8).collect();
    let sc = run_in(&dir, &["session", "cancel", &prefix]);
    assert!(sc.status.success(), "{}", combined(&sc));
    let seen = app.seen.lock().unwrap().clone();
    assert!(
        seen.iter().any(|r| r == &format!("POST /api/sessions/{sid}/cancel")),
        "{seen:?}"
    );
    let unknown = run_in(&dir, &["session", "cancel", "no-such-id"]);
    assert!(!unknown.status.success());
    assert!(combined(&unknown).contains("no-such-id"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn help_and_completions_list_the_new_parity_commands() {
    let dir = root("help");
    let help = run_in(&dir, &["--help"]);
    assert!(help.status.success(), "{}", stderr(&help));
    let h = stdout(&help);
    for cmd in ["vendor", "image", "net", "models", "settings", "permission", "tools", "update", "auth"] {
        assert!(h.contains(cmd), "close --help missing {cmd}");
    }
    let models = run_in(&dir, &["models", "--help"]);
    let mh = stdout(&models);
    for sub in ["edit", "add", "discover", "use", "remove"] {
        assert!(mh.contains(sub), "models --help missing {sub}: {mh}");
    }
    let permission = run_in(&dir, &["permission", "--help"]);
    assert!(stdout(&permission).contains("rules"));
    let auth = run_in(&dir, &["auth", "--help"]);
    let ah = stdout(&auth);
    assert!(ah.contains("migrate") && ah.contains("retry"), "{ah}");
    let tools = run_in(&dir, &["tools", "--help"]);
    let th = stdout(&tools);
    assert!(th.contains("stored") && th.contains("delete"), "{th}");
    let item = run_in(&dir, &["item", "--help"]);
    let ih = stdout(&item);
    assert!(ih.contains("cancel") && ih.contains("status"), "{ih}");

    let comp = run_in(&dir, &["completions", "bash"]);
    assert!(comp.status.success(), "{}", stderr(&comp));
    let c = stdout(&comp);
    for cmd in ["vendor", "image", "net"] {
        assert!(c.contains(cmd), "bash completions missing {cmd}");
    }
    let zsh = run_in(&dir, &["completions", "zsh"]);
    let z = stdout(&zsh);
    for cmd in ["vendor", "image", "net"] {
        assert!(z.contains(cmd), "zsh completions missing {cmd}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
