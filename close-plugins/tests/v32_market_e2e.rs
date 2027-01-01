//! v3.2 plugin market end-to-end: local index validation, search/status,
//! versioned install/upgrade/uninstall, provenance rejection, signed remote
//! wasm install over loopback HTTP, and the disabled-manifest sidecar.

use std::path::PathBuf;

use serde_json::json;

use close_plugins::market::{self, InstallOptions};
use close_plugins::registry::ExtensionRegistry;
use close_plugins::sign;

fn write_file(path: &std::path::Path, body: &str) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

fn manifest_pkg(root: &std::path::Path, dir: &str, id: &str, version: &str) -> PathBuf {
    let pkg = root.join(dir).join(id);
    write_file(
        &pkg.join("plugin.toml"),
        &format!(
            "id = \"{id}\"\nname = \"Hello Plugin\"\nversion = \"{version}\"\ndescription = \"demo plugin\"\nskills = [\"skills\"]\n"
        ),
    );
    write_file(&pkg.join("skills").join("hello").join("SKILL.md"), "---\nname: hello\ndescription: demo skill\n---\n\nUse hello.\n");
    pkg
}

#[test]
fn market_e2e_install_upgrade_provenance_and_uninstall() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!("close-v32-market-{}-{stamp}", std::process::id()));
    let home = root.join("home");
    let manifest_root = root.join("manifest-plugins");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_PLUGIN_DIR", &manifest_root);

    manifest_pkg(&root, "pkg-v1", "hello-plugin", "1.0.0");
    manifest_pkg(&root, "pkg-v11", "hello-plugin", "1.1.0");
    manifest_pkg(&root, "pkg-v2", "hello-plugin", "2.0.0");
    let index_doc = json!({
        "format": 1,
        "title": {"en": "Test Market", "zh": "\u{6d4b}\u{8bd5}\u{5e02}\u{573a}"},
        "metadata": {
            "categories": {"demo": {"title": "Demo"}},
            "labels": {"official": {"title": "Official"}},
            "sortKeys": {"rank": {"title": "Rank", "order": "asc"}}
        },
        "plugins": [{
            "name": "hello-plugin",
            "title": "Hello Plugin",
            "description": "demo plugin for tests",
            "author": "Close",
            "metadata": {"category": "demo", "keywords": ["hello", "demo"], "labels": ["official"], "sortKeys": {"rank": 1}},
            "versions": [
                {"version": "1.0.0", "kind": "manifest", "source": {"type": "local", "path": "pkg-v1/hello-plugin"}, "publishTimestamp": 100},
                {"version": "1.1.0", "kind": "manifest", "source": {"type": "local", "path": "pkg-v11/hello-plugin"}, "publishTimestamp": 200},
                {"version": "2.0.0", "kind": "manifest", "source": {"type": "local", "path": "pkg-v2/hello-plugin"}, "engines": {"close": ">=9.0.0"}, "publishTimestamp": 300}
            ]
        }]
    });
    let index_path = root.join("index.json");
    write_file(&index_path, &serde_json::to_string_pretty(&index_doc).unwrap());

    let loaded = market::load_index(index_path.to_str().unwrap()).expect("load local index");
    let mut reg = ExtensionRegistry::default();

    // Search: default version skips the incompatible 2.0.0.
    let result = market::search(
        &loaded,
        &market::MarketQuery { text: Some("demo".into()), ..Default::default() },
        &reg,
        close_core::CORE_VERSION,
        "en",
    )
    .unwrap();
    assert_eq!(result.total, 1);
    assert_eq!(result.entries[0].default_version.as_deref(), Some("1.1.0"));
    assert_eq!(result.entries[0].installation_status, market::InstallationStatus::NotInstalled);

    let opts = InstallOptions {
        plugins_dir: close_plugins::plugins_dir(),
        trusted_keys: sign::load_trusted_keys(),
        allow_unsigned_local: true,
        runtime_version: close_core::CORE_VERSION.to_string(),
    };
    let plugin = market::find_plugin(&loaded, "hello-plugin").unwrap();

    // Explicit install of 1.0.0.
    let v1 = market::resolve_version(plugin, Some("1.0.0"), close_core::CORE_VERSION).unwrap();
    let outcome = market::install(&loaded, plugin, v1, &opts, &mut reg).expect("install 1.0.0");
    assert_eq!(outcome.record.version, "1.0.0");
    assert_eq!(outcome.record.kind, "manifest");
    assert_eq!(outcome.upgraded_from, None);
    reg.save().unwrap();
    let installed = close_core::plugin_manifest::installed();
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].version, "1.0.0");
    assert!(installed[0].skill_roots().len() == 1, "skill root installed");

    // Search now reports update-available toward 1.1.0.
    let after = market::search(
        &loaded,
        &market::MarketQuery { text: Some("hello".into()), ..Default::default() },
        &reg,
        close_core::CORE_VERSION,
        "en",
    )
    .unwrap();
    assert_eq!(after.entries[0].installation_status, market::InstallationStatus::UpdateAvailable);
    assert_eq!(after.entries[0].installed_version.as_deref(), Some("1.0.0"));

    // Upgrade to 1.1.0 via upgrade().
    let upgraded = market::upgrade(&loaded, "hello-plugin", &opts, &mut reg).expect("upgrade");
    assert_eq!(upgraded.record.version, "1.1.0");
    assert_eq!(upgraded.upgraded_from.as_deref(), Some("1.0.0"));
    reg.save().unwrap();
    assert_eq!(close_core::plugin_manifest::installed()[0].version, "1.1.0");
    // Second upgrade is a no-op ("up-to-date").
    let again = market::upgrade(&loaded, "hello-plugin", &opts, &mut reg).unwrap_err();
    assert_eq!(again.code, "up-to-date");

    // Downgrade is refused.
    let v1_again = market::resolve_version(plugin, Some("1.0.0"), close_core::CORE_VERSION).unwrap();
    let down = market::install(&loaded, plugin, v1_again, &opts, &mut reg).unwrap_err();
    assert_eq!(down.code, "downgrade");

    // Disabling writes the sidecar the core loader reads.
    reg.set_enabled("hello-plugin", false).unwrap();
    reg.save().unwrap();
    assert!(close_core::plugin_manifest::installed().is_empty(), "disabled manifest must not load");
    reg.set_enabled("hello-plugin", true).unwrap();
    reg.save().unwrap();
    assert_eq!(close_core::plugin_manifest::installed().len(), 1);

    // Uninstall removes the manifest directory and the registry record.
    let removed = market::uninstall("hello-plugin", &close_plugins::plugins_dir(), &mut reg).unwrap();
    assert_eq!(removed.id, "hello-plugin");
    reg.save().unwrap();
    assert!(close_core::plugin_manifest::installed().is_empty());
    assert!(!manifest_root.join("hello-plugin").exists());

    // ---- Remote sources are refused in local-only mode ----
    let remote_index = market::load_index("https://market.example.com/index.json").unwrap_err();
    assert_eq!(remote_index.code, "local-only", "{remote_index}");
    let remote_doc = json!({
        "format": 1,
        "title": "Remote",
        "plugins": [{
            "name": "remote-tool",
            "title": "Remote Tool",
            "versions": [{
                "version": "1.0.0",
                "kind": "wasm",
                "source": {"type": "http", "url": "https://example.com/tool.wasm"}
            }]
        }]
    });
    let remote_parse = market::parse_market_index(&remote_doc).unwrap_err();
    assert!(remote_parse.message.contains("local-only"), "{remote_parse}");

    // ---- Local wasm provenance: integrity + signature verification ----
    let wasm = b"\0asm\x01\x00\x00\x00".to_vec();
    let wasm_b3 = close_plugins::provenance::blake3_hex(&wasm);
    let wasm_dir = root.join("wasm-src");
    std::fs::create_dir_all(&wasm_dir).unwrap();
    std::fs::write(wasm_dir.join("local-tool_1.0.0.wasm"), &wasm).unwrap();
    sign::keygen().expect("keygen into temp home");
    let trusted = sign::load_trusted_keys();
    assert!(!trusted.is_empty());
    let sig = sign::sign_bytes(&wasm).unwrap();
    std::fs::write(wasm_dir.join("local-tool.sig"), &sig).unwrap();

    let wasm_index_doc = json!({
        "format": 1,
        "title": "Local wasm index",
        "plugins": [{
            "name": "local-tool",
            "title": "Local Tool",
            "versions": [{
                "version": "1.0.0",
                "kind": "wasm",
                "id": "local-tool",
                "source": {"type": "local", "path": "wasm-src"},
                "file": "local-tool_1.0.0.wasm",
                "integrity": {"blake3": wasm_b3}
            }]
        }]
    });
    let wasm_index_path = root.join("wasm-index.json");
    write_file(&wasm_index_path, &serde_json::to_string_pretty(&wasm_index_doc).unwrap());
    let wasm_loaded = market::load_index(wasm_index_path.to_str().unwrap()).unwrap();
    let wasm_plugin = market::find_plugin(&wasm_loaded, "local-tool").unwrap();

    // Explicitly disallow unsigned local installs: an unsigned wasm is refused.
    let strict_opts = InstallOptions { allow_unsigned_local: false, ..opts.clone() };
    let unsigned = market::install(&wasm_loaded, wasm_plugin, &wasm_plugin.versions[0], &strict_opts, &mut reg).unwrap_err();
    assert_eq!(unsigned.code, "untrusted-signature", "{unsigned}");
    assert!(!close_plugins::plugins_dir().join("local-tool_1.0.0.wasm").exists());

    // Signed local wasm with matching hash installs and verifies the signature.
    let signed_opts = InstallOptions { allow_unsigned_local: false, trusted_keys: trusted, ..opts.clone() };
    let ok = market::install(&wasm_loaded, wasm_plugin, &wasm_plugin.versions[0], &signed_opts, &mut reg)
        .expect("signed local install");
    assert!(ok.record.signature_verified);
    assert_eq!(ok.record.kind, "wasm");
    assert!(close_plugins::plugins_dir().join("local-tool_1.0.0.wasm").is_file());
    assert!(close_plugins::plugins_dir().join("local-tool.sig").is_file());
    assert!(close_plugins::plugins_dir().join("local-tool.hash").is_file());
    reg.save().unwrap();
    let reloaded = ExtensionRegistry::load_from(&reg_path(&home));
    assert_eq!(reloaded.get("local-tool").unwrap().version, "1.0.0");

    // Tampered hash is refused before any file is written.
    let mut bad_hash_doc = wasm_index_doc.clone();
    bad_hash_doc["plugins"][0]["versions"][0]["integrity"]["blake3"] = json!("0".repeat(64));
    let bad_index_path = root.join("bad-index.json");
    write_file(&bad_index_path, &serde_json::to_string_pretty(&bad_hash_doc).unwrap());
    let bad_loaded = market::load_index(bad_index_path.to_str().unwrap()).unwrap();
    let bad_plugin = market::find_plugin(&bad_loaded, "local-tool").unwrap();
    let bad = market::install(&bad_loaded, bad_plugin, &bad_plugin.versions[0], &signed_opts, &mut reg).unwrap_err();
    assert_eq!(bad.code, "integrity-mismatch", "{bad}");

    let _ = std::fs::remove_dir_all(&root);
    std::env::remove_var("CLOSE_CODE_HOME");
    std::env::remove_var("CLOSE_PLUGIN_DIR");
}

fn reg_path(home: &std::path::Path) -> PathBuf {
    home.join("plugins").join("registry.json")
}

// v4.0.0 (P2-4): a manifest plugin that ships hooks (arbitrary commands) is
// treated as unsigned local code: rejected unless allow_unsigned_local is
// explicitly set. A skills-only manifest still installs and is labelled
// signature_verified=false.
#[test]
fn manifest_plugin_with_hooks_requires_explicit_unsigned_confirmation() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!("close-v400-mh-{}-{stamp}", std::process::id()));
    let home = root.join("home");
    let plugin_dir = root.join("plugins");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_PLUGIN_DIR", &plugin_dir);

    let pkg = root.join("pkg").join("hook-plugin");
    write_file(
        &pkg.join("plugin.toml"),
        "id = \"hook-plugin\"\nname = \"Hook Plugin\"\nversion = \"1.0.0\"\ndescription = \"demo\"\nskills = [\"skills\"]\n\n[[hooks]]\nevent = \"pre_tool_use\"\nmatcher = \"run_shell\"\ncommand = \"echo hi\"\n",
    );
    write_file(
        &pkg.join("skills").join("hello").join("SKILL.md"),
        "---\nname: hello\ndescription: demo\n---\n\nUse hello.\n",
    );
    let index_doc = json!({
        "format": 1,
        "title": {"en": "Hooks Market"},
        "metadata": {"categories": {"demo": {"title": "Demo"}}},
        "plugins": [{
            "name": "hook-plugin",
            "title": "Hook Plugin",
            "description": "manifest with hooks",
            "metadata": {"category": "demo"},
            "versions": [{"version": "1.0.0", "kind": "manifest", "source": {"type": "local", "path": "pkg/hook-plugin"}}]
        }]
    });
    let index_path = root.join("index.json");
    write_file(&index_path, &serde_json::to_string_pretty(&index_doc).unwrap());
    let loaded = market::load_index(index_path.to_str().unwrap()).expect("load index");
    let plugin = market::find_plugin(&loaded, "hook-plugin").unwrap();
    let version = market::resolve_version(plugin, Some("1.0.0"), close_core::CORE_VERSION).unwrap();
    let mut reg = ExtensionRegistry::default();

    let strict = InstallOptions {
        plugins_dir: close_plugins::plugins_dir(),
        trusted_keys: sign::load_trusted_keys(),
        allow_unsigned_local: false,
        runtime_version: close_core::CORE_VERSION.to_string(),
    };
    let err = market::install(&loaded, plugin, version, &strict, &mut reg).unwrap_err();
    assert_eq!(err.code, "untrusted-signature", "{err}");
    assert!(err.message.contains("allow_unsigned_local"), "{err}");
    assert!(!close_core::plugin_manifest::installed().iter().any(|p| p.id == "hook-plugin"));

    let confirmed = InstallOptions { allow_unsigned_local: true, ..strict };
    let outcome = market::install(&loaded, plugin, version, &confirmed, &mut reg).expect("explicit confirm installs");
    assert_eq!(outcome.record.kind, "manifest");
    assert!(!outcome.record.signature_verified, "unsigned manifest stays labelled unverified");
    let _ = std::fs::remove_dir_all(&root);
}
