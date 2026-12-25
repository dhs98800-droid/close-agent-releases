use super::*;
use std::sync::atomic::AtomicUsize;

fn tmp_root(tag: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("close-profile-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_patch(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

#[test]
fn layer_precedence_bundle_config_profile_home_overlay() {
    let root = tmp_root("layers");
    write_patch(
        &root.join("bundles/acme/bundle.toml"),
        r#"
[bundle]
id = "acme"
version = "1.2.0"
patch = ["bundle.patch.toml"]
"#,
    );
    write_patch(
        &root.join("bundles/acme/bundle.patch.toml"),
        r#"
[[patch]]
id = "tools"
merge = { timeout_secs = 111, search_engine = "bundle" }
"#,
    );
    write_patch(
        &root.join("profiles/dev/profile.toml"),
        r#"
[profile]
name = "dev"
bundles = ["@close/base", "acme"]
"#,
    );
    write_patch(
        &root.join("profiles/dev/close.patch.toml"),
        r#"
[[patch]]
id = "tools"
merge = { timeout_secs = 222 }
"#,
    );
    write_patch(
        &root.join("close.patch.toml"),
        r#"
[[patch]]
id = "tools"
merge = { timeout_secs = 333 }
"#,
    );
    let overlay = root.join("overlay.toml");
    write_patch(
        &overlay,
        r#"
[[patch]]
id = "tools"
merge = { timeout_secs = 444 }
"#,
    );
    let user = r#"
[tools]
timeout_secs = 100
search_engine = "user"
"#;
    let comp = compose_with_root(&root, "dev", &[overlay.clone()], Some(user)).unwrap();
    let cfg = comp.to_config_prefs().unwrap();
    assert_eq!(cfg.tools.timeout_secs, 444, "overlay is highest precedence");
    // Remove overlay: home patch wins.
    let comp2 = compose_with_root(&root, "dev", &[], Some(user)).unwrap();
    assert_eq!(comp2.to_config_prefs().unwrap().tools.timeout_secs, 333);
    // Bundle merges into defaults AND user config replaces row; without
    // profile, home, and overlay layers, the user's value wins over the bundle.
    let kinds: Vec<String> = comp.report.layers.iter().map(|l| l.kind.clone()).collect();
    assert_eq!(
        kinds,
        vec![
            "builtin-defaults",
            "bundle",
            "bundle",
            "user-config",
            "profile-patch",
            "home-patch",
            "overlay"
        ]
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn replace_merge_create_disable_remove_and_insert_semantics() {
    let root = tmp_root("ops");
    write_patch(
        &root.join("profiles/default/profile.toml"),
        r#"
[profile]
name = "default"
bundles = ["@close/base"]
"#,
    );
    write_patch(
        &root.join("profiles/default/close.patch.toml"),
        r#"
[[patch]]
id = "custom"
create = true
config = { enabled = true }

[[patch]]
id = "custom"
merge = { count = 3 }

[[patch]]
id = "service-mcp"
name = "@close/mcp"
disabled = true

[[patch]]
id = "extra-a"
name = "@acme/a"
kind = "plugin"
create = true

[[patch]]
remove = true
insert = [
  { id = "extra-b", name = "@acme/b", kind = "plugin" },
  { id = "extra-a", remove = true },
]
"#,
    );
    let comp = compose_with_root(&root, "default", &[], None).unwrap();
    let cfg = comp.to_config_prefs().unwrap();
    assert!(comp
        .report
        .rows
        .iter()
        .any(|r| r.id == "custom" && r.kind == "config"));
    assert_eq!(
        comp.report
            .rows
            .iter()
            .find(|r| r.id == "custom")
            .unwrap()
            .config,
        toml::Value::Table(toml::Table::from_iter([
            ("enabled".to_string(), toml::Value::Boolean(true)),
            ("count".to_string(), toml::Value::Integer(3)),
        ]))
    );
    assert!(!comp.plugin_enabled("service-mcp", "@close/mcp"));
    assert!(comp.plugin_enabled("service-provider", "@close/provider"));
    assert!(comp.report.rows.iter().any(|r| r.id == "extra-b"));
    // insert's second entry has remove=true, which removes extra-a.
    assert!(!comp.report.rows.iter().any(|r| r.id == "extra-a"));
    // Unknown section patch without create warns instead of failing.
    write_patch(
        &root.join("close.patch.toml"),
        r#"[[patch]]
id = "does-not-exist"
config = { x = 1 }
"#,
    );
    let comp2 = compose_with_root(&root, "default", &[], None).unwrap();
    assert!(comp2
        .report
        .warnings
        .iter()
        .any(|w| w.contains("does-not-exist")));
    assert!(comp2.to_config_prefs().is_ok());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn missing_retired_and_platform_bundles_are_skipped_not_fatal() {
    let root = tmp_root("skip");
    write_patch(
        &root.join("profiles/dev/profile.toml"),
        r#"
[profile]
name = "dev"
bundles = ["@close/base", "missing-bundle", "wrong-platform"]
"#,
    );
    write_patch(
        &root.join("bundles/wrong-platform/bundle.toml"),
        r#"
[bundle]
id = "wrong-platform"
patch = ["p.toml"]
platforms = ["plan9"]
"#,
    );
    write_patch(
        &root.join("bundles/wrong-platform/p.toml"),
        "patch = []
",
    );
    let comp = compose_with_root(&root, "dev", &[], None).unwrap();
    let skipped: Vec<String> = comp
        .report
        .skipped_bundles
        .iter()
        .map(|s| s.bundle.clone())
        .collect();
    assert_eq!(skipped, vec!["missing-bundle", "wrong-platform"]);
    // base bundle still applied
    assert!(comp.plugin_enabled("service-storage", "@close/storage"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn template_profiles_work_without_a_directory_and_bad_patch_fails() {
    let root = tmp_root("tpl");
    let comp = compose_with_root(&root, "desktop", &[], None).unwrap();
    assert_eq!(comp.report.bundles, vec!["@close/base", "@close/desktop"]);
    assert!(comp.plugin_enabled("service-provider", "@close/provider"));
    // Unknown custom profile is an error.
    let err = compose_with_root(&root, "no-such-profile", &[], None).unwrap_err();
    assert!(matches!(err, ProfileError::ProfileNotFound { .. }));
    // Malformed profile patch fails composition.
    write_patch(
        &root.join("profiles/default/close.patch.toml"),
        "[[patch]]
id = 1
",
    );
    let err = compose_with_root(&root, "default", &[], None).unwrap_err();
    assert!(matches!(err, ProfileError::PatchFile { .. }));
    // Empty patch file fails with the actionable message.
    write_patch(
        &root.join("profiles/default/close.patch.toml"),
        "# only a comment
",
    );
    let err = compose_with_root(&root, "default", &[], None).unwrap_err();
    assert!(matches!(err, ProfileError::EmptyPatchFile { .. }));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn optional_bundles_patch_default_config_rows() {
    let root = tmp_root("optional");
    write_patch(
        &root.join("profiles/default/profile.toml"),
        r#"[profile]
name = "default"
bundles = ["@close/base", "@close/network-strict", "@close/sandbox-readonly"]
"#,
    );
    let comp = compose_with_root(&root, "default", &[], None).unwrap();
    let cfg = comp.to_config_prefs().unwrap();
    assert_eq!(cfg.net.mode, "strict");
    assert_eq!(cfg.tools.sandbox, "read-only");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn hmr_detects_edits_reloads_and_keeps_last_good_on_failure() {
    let root = tmp_root("hmr");
    write_patch(
        &root.join("profiles/default/profile.toml"),
        r#"[profile]
name = "default"
bundles = ["@close/base"]
"#,
    );
    write_patch(
        &root.join("profiles/default/close.patch.toml"),
        r#"[[patch]]
id = "tools"
merge = { timeout_secs = 120 }
"#,
    );
    let hmr = Arc::new(ConfigHmr::new_at(root.clone()));
    let events = Arc::new(Mutex::new(Vec::<ReloadEvent>::new()));
    let ev2 = Arc::clone(&events);
    hmr.add_listener(move |ev| ev2.lock().push(ev.clone()));
    hmr.start_shared(25);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while hmr.last_good().is_none() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        hmr.last_good()
            .unwrap()
            .to_config_prefs()
            .unwrap()
            .tools
            .timeout_secs,
        120
    );
    let gen0 = hmr.status().generation;
    // Edit the patch.
    write_patch(
        &root.join("profiles/default/close.patch.toml"),
        r#"[[patch]]
id = "tools"
merge = { timeout_secs = 240 }
"#,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while hmr.status().generation == gen0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        hmr.status().generation > gen0,
        "edit should trigger a reload"
    );
    assert_eq!(
        hmr.last_good()
            .unwrap()
            .to_config_prefs()
            .unwrap()
            .tools
            .timeout_secs,
        240
    );
    assert!(events.lock().iter().any(|e| e.ok));
    // Write a broken patch: reload fails, last good snapshot stays at 240.
    write_patch(
        &root.join("profiles/default/close.patch.toml"),
        "[[patch]]
id = 7
",
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while hmr.status().failures == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(hmr.status().failures >= 1, "broken edit must be reported");
    assert!(hmr.status().last_error.is_some());
    assert_eq!(
        hmr.last_good()
            .unwrap()
            .to_config_prefs()
            .unwrap()
            .tools
            .timeout_secs,
        240,
        "a malformed edit must not discard the last good configuration"
    );
    assert!(events.lock().iter().any(|e| !e.ok));
    // Fix it again: the watcher recovers.
    write_patch(
        &root.join("profiles/default/close.patch.toml"),
        r#"[[patch]]
id = "tools"
merge = { timeout_secs = 360 }
"#,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while hmr
        .last_good()
        .unwrap()
        .to_config_prefs()
        .unwrap()
        .tools
        .timeout_secs
        != 360
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        hmr.last_good()
            .unwrap()
            .to_config_prefs()
            .unwrap()
            .tools
            .timeout_secs,
        360
    );
    hmr.stop();
    assert!(!hmr.is_running());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn manual_reload_without_start_reports_events() {
    let root = tmp_root("manual");
    let hmr = ConfigHmr::new_at(root.clone());
    let ev = hmr.reload_now().unwrap();
    assert!(ev.ok);
    assert_eq!(ev.profile, active_profile_name());
    assert_eq!(
        ev.layer_count, 2,
        "builtin defaults + @close/base bundle layer"
    );
    let _ = std::fs::remove_dir_all(&root);
}
#[test]
fn config_load_user_config_applies_layers_and_keeps_last_good_on_bad_patch() {
    let guard = crate::test_support::lock_env();
    let dir = tmp_root("config-layers");
    std::env::set_var("CLOSE_CODE_HOME", &dir);
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    write_patch(&dir.join("config.toml"), "[tools]\ntimeout_secs = 90\n");
    write_patch(
        &dir.join("profiles/default/profile.toml"),
        "[profile]\nname = \"default\"\nbundles = [\"@close/base\"]\n",
    );
    let patch = dir.join("profiles/default/close.patch.toml");
    write_patch(
        &patch,
        "[[patch]]\nid = \"tools\"\nmerge = { timeout_secs = 150 }\n",
    );
    crate::config::Config::invalidate_cache();
    let cfg = crate::config::Config::load_user_config().unwrap();
    assert_eq!(
        cfg.tools.timeout_secs, 150,
        "profile patch merges over config.toml"
    );

    write_patch(
            &patch,
            "[[patch]]\nid = \"tools\"\nmerge = { timeout_secs = 150, search_engine = \"profile-engine\" }\n",
        );
    let cfg2 = crate::config::Config::load_user_config().unwrap();
    assert_eq!(cfg2.tools.search_engine, "profile-engine");

    // A malformed patch must not reset the running configuration: the
    // previous good config is kept.
    write_patch(&patch, "[[patch]]\nid = 7\n");
    let cfg3 = crate::config::Config::load_user_config().unwrap();
    assert_eq!(cfg3.tools.timeout_secs, 150);
    assert_eq!(cfg3.tools.search_engine, "profile-engine");

    // Fixing the patch is picked up on the next read (fingerprint changed).
    write_patch(
        &patch,
        "[[patch]]\nid = \"tools\"\nmerge = { timeout_secs = 180 }\n",
    );
    let cfg4 = crate::config::Config::load_user_config().unwrap();
    assert_eq!(cfg4.tools.timeout_secs, 180);

    // Home patch outranks the profile patch.
    write_patch(
        &dir.join("close.patch.toml"),
        "[[patch]]\nid = \"tools\"\nmerge = { timeout_secs = 210 }\n",
    );
    let cfg5 = crate::config::Config::load_user_config().unwrap();
    assert_eq!(cfg5.tools.timeout_secs, 210);

    // Without config.toml, an existing profile layer still composes over
    // built-in defaults (load_auto path).
    let _ = std::fs::remove_file(dir.join("config.toml"));
    crate::config::Config::invalidate_cache();
    let auto = crate::config::Config::load_auto();
    assert_eq!(auto.tools.timeout_secs, 210);
    assert!(auto.kernel.max_tasks > 0, "defaults still present");

    drop(guard);
    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn plugin_toggle_writes_minimal_patch_and_round_trips() {
    let root = tmp_root("toggle");
    assert!(
        set_plugin_enabled_in(&root, "default", "service-mcp", Some("@close/mcp"), false).unwrap()
    );
    let comp = compose_with_root(&root, "default", &[], None).unwrap();
    assert!(!comp.plugin_enabled("service-mcp", "@close/mcp"));
    assert!(root.join("profiles/default/profile.toml").exists());
    let patch_path = root.join("profiles/default/close.patch.toml");
    let raw = std::fs::read_to_string(&patch_path).unwrap();
    assert!(
        raw.contains("service-mcp"),
        "patch writes the row id: {raw}"
    );
    assert!(
        !set_plugin_enabled_in(&root, "default", "service-mcp", Some("@close/mcp"), false).unwrap()
    );
    assert!(
        set_plugin_enabled_in(&root, "default", "service-mcp", Some("@close/mcp"), true).unwrap()
    );
    let comp = compose_with_root(&root, "default", &[], None).unwrap();
    assert!(comp.plugin_enabled("service-mcp", "@close/mcp"));
    let raw = std::fs::read_to_string(&patch_path).unwrap();
    assert!(
        !raw.contains("service-mcp"),
        "redundant toggle-only override removed: {raw}"
    );
    let err = set_plugin_enabled_in(&root, "default", "no-such-row", None, false).unwrap_err();
    assert!(matches!(err, ProfileError::PatchFile { .. }));

    write_patch(
        &patch_path,
        "[[patch]]\nid = \"tools\"\nmerge = { timeout_secs = 77 }\n",
    );
    assert!(
        set_plugin_enabled_in(&root, "default", "service-mcp", Some("@close/mcp"), false).unwrap()
    );
    let comp = compose_with_root(&root, "default", &[], None).unwrap();
    assert_eq!(comp.to_config_prefs().unwrap().tools.timeout_secs, 77);
    assert!(!comp.plugin_enabled("service-mcp", "@close/mcp"));
    let _ = std::fs::remove_dir_all(&root);
}
