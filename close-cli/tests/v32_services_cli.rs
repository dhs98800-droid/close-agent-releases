//! v3.2 CLI surface: services, profile, plugin status commands.

use std::process::Command;

fn close_in(home: &std::path::Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_close"));
    let data = home.join("data");
    let _ = std::fs::create_dir_all(&data);
    c.env("HOME", home)
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("CLOSE_CODE_KEYRING", "memory");
    c
}

fn run_json(home: &std::path::Path, args: &[&str]) -> serde_json::Value {
    let out = close_in(home).args(args).output().expect("spawn close");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "close {:?} failed: {stdout}{stderr}",
        args
    );
    assert!(!stdout.contains('\x1b'), "ANSI leaked to pipe: {stdout:?}");
    serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("not JSON ({e}): {stdout}"))
}

#[test]
fn services_profile_and_plugin_status_commands_work_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    // --- close services --json --------------------------------------------
    let services = run_json(&home, &["services", "--json"]);
    let names: Vec<String> = services["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap_or("").to_string())
        .collect();
    for required in ["provider", "tools", "sandbox", "storage", "approval", "mcp", "plugins"] {
        assert!(names.contains(&required.to_string()), "missing service {required}: {names:?}");
    }
    let plugins = services["plugins"].as_array().unwrap();
    for pid in ["service-provider", "service-mcp", "service-tools"] {
        assert!(
            plugins.iter().any(|p| p["id"] == pid && p["state"] == "active"),
            "missing active plugin {pid}: {plugins:?}"
        );
    }
    assert_eq!(services["profile"]["ok"], true);
    assert_eq!(services["profile"]["profile"], "default");
    assert!(services["profile"]["layers"].as_array().unwrap().len() >= 1);
    assert!(services["hmr"]["interval_ms"].is_u64());

    // --- close profile show --json ----------------------------------------
    let shown = run_json(&home, &["profile", "show", "--json"]);
    assert_eq!(shown["ok"], true);
    assert_eq!(shown["profile"], "default");
    assert!(shown["bundles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b == "@close/base"));
    let row_ids: Vec<&str> = shown["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert!(row_ids.contains(&"service-provider"), "rows: {row_ids:?}");
    assert!(row_ids.contains(&"tools"), "default config rows present: {row_ids:?}");

    // --- close profile templates --json -----------------------------------
    let templates = run_json(&home, &["profile", "templates", "--json"]);
    let tnames: Vec<&str> = templates["templates"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tnames.contains(&"default") && tnames.contains(&"desktop"));

    // --- close profile reload --json --------------------------------------
    let reloaded = run_json(&home, &["profile", "reload", "--json"]);
    assert_eq!(reloaded["ok"], true);
    assert_eq!(reloaded["profile"], "default");
    assert!(reloaded["generation"].as_u64().unwrap_or(0) >= 1);

    // --- close profile toggle (enable/disable plugin row) ------------------
    let toggled = run_json(
        &home,
        &["profile", "toggle", "service-mcp", "--name", "@close/mcp", "--disable", "--json"],
    );
    assert_eq!(toggled["changed"], true);
    assert_eq!(toggled["enabled"], false);
    let services = run_json(&home, &["services", "--json"]);
    assert!(
        !services["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "service-mcp"),
        "disabled service-mcp row must not mount after toggle"
    );
    let toggled = run_json(
        &home,
        &["profile", "toggle", "service-mcp", "--name", "@close/mcp", "--enable", "--json"],
    );
    assert_eq!(toggled["changed"], true);
    assert_eq!(toggled["enabled"], true);
    let services = run_json(&home, &["services", "--json"]);
    assert!(services["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["id"] == "service-mcp" && p["state"] == "active"));

    // --- close plugin status --json ---------------------------------------
    let status = run_json(&home, &["plugin", "status", "--json"]);
    assert!(status["service_plugins"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["id"] == "service-mcp"));
    assert!(status["installed_plugins"].as_array().is_some());
    assert!(status["services"].as_array().is_some());

    // --- help lists the new surfaces --------------------------------------
    let out = close_in(&home).arg("--help").output().expect("spawn close --help");
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success());
    assert!(help.contains("services"), "help lacks services: {help}");
    assert!(help.contains("profile"), "help lacks profile: {help}");
}
