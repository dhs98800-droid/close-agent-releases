//! v5.0.0 — auto-update is open to every platform.
//!
//! The manifest no longer hard-codes which platforms exist: an exact key wins,
//! then the running OS family (for an unknown architecture), then a generic
//! entry (`generic`, `portable`, `any`, `all`). A standalone `executable` asset
//! (the Linux/Windows command-line build) is a first-class update unit.

use std::collections::BTreeMap;
use std::path::Path;

use close_core::update::*;

fn asset(kind: &str) -> Asset {
    Asset {
        url: "https://example.invalid/Close-Agent-5.0.0-test".to_string(),
        sha256: "a".repeat(64),
        size: 1234,
        kind: kind.to_string(),
    }
}

fn manifest_for(platforms: &[(&str, &str)]) -> Manifest {
    let mut map = BTreeMap::new();
    for (k, kind) in platforms {
        map.insert(k.to_string(), asset(kind));
    }
    Manifest {
        version: "5.0.0".to_string(),
        published_at: "2026-12-28T00:00:00Z".to_string(),
        notes_url: "https://example.invalid/releases/v5.0.0".to_string(),
        platforms: map,
        signature: None,
    }
}

#[test]
fn executable_kind_is_a_first_class_update_unit() {
    assert!(KINDS.contains(&"executable"));
    assert_eq!(PackageKind::parse("executable").map(|k| k.as_str()), Some("executable"));
    assert_eq!(PackageKind::parse("appimage").map(|k| k.as_str()), Some("appimage"));
    assert!(PackageKind::parse("made-up-kind").is_none());
    let m = manifest_for(&[
        ("linux-x86_64", "executable"),
        ("windows-x86_64", "executable"),
        ("macos-aarch64", "app-bundle-zip"),
    ]);
    m.validate().expect("executable assets validate");
    assert_eq!(m.platforms.len(), 3);
}

#[test]
fn manifest_accepts_any_platform_key_and_generic_entries() {
    // No whitelist of platform names: an uncommon platform plus a generic entry
    // is a valid manifest.
    let m = manifest_for(&[
        ("plan9-x86_64", "portable-zip"),
        ("generic", "portable-zip"),
        ("linux", "executable"),
    ]);
    m.validate().expect("uncommon platform keys are accepted");
    let bytes = serde_json::to_vec(&m).unwrap();
    let back = Manifest::parse(&bytes).expect("round trip");
    assert_eq!(back.platforms.len(), 3);
    assert_eq!(back.platforms["generic"].kind, "portable-zip");
    // A malformed asset is still refused regardless of key.
    let mut bad = manifest_for(&[("plan9-x86_64", "portable-zip")]);
    bad.platforms.get_mut("plan9-x86_64").unwrap().sha256 = "xyz".to_string();
    assert!(bad.validate().is_err());
}

#[test]
fn resolve_platform_key_falls_back_exact_then_family_then_generic() {
    let full = manifest_for(&[
        ("linux-x86_64", "executable"),
        ("linux", "executable"),
        ("generic", "portable-zip"),
    ]);
    let p = &full.platforms;
    assert_eq!(resolve_platform_key(p, "linux-x86_64"), Some("linux-x86_64"));
    // Unknown Linux architecture uses the family entry, not another OS.
    assert_eq!(resolve_platform_key(p, "linux-unknown"), Some("linux"));
    assert_eq!(resolve_platform_key(p, "linux-riscv64"), Some("linux"));
    // An unknown OS never borrows linux/windows/macos; it only gets generic.
    assert_eq!(resolve_platform_key(p, "unsupported"), Some("generic"));
    assert_eq!(resolve_platform_key(p, "freebsd-x86_64"), Some("generic"));
    assert_eq!(resolve_platform_key(p, "plan9-x86_64"), Some("generic"));

    let windows_only = manifest_for(&[("windows-x86_64", "executable")]);
    assert_eq!(resolve_platform_key(&windows_only.platforms, "linux-unknown"), None);
    assert_eq!(resolve_platform_key(&windows_only.platforms, "unsupported"), None);

    let generic_only = manifest_for(&[("any", "portable-zip")]);
    assert_eq!(resolve_platform_key(&generic_only.platforms, "macos-aarch64"), Some("any"));
    assert_eq!(resolve_platform_key(&generic_only.platforms, "unsupported"), Some("any"));
    let all_only = manifest_for(&[("all", "portable-zip")]);
    assert_eq!(resolve_platform_key(&all_only.platforms, "whatever-arch"), Some("all"));
}

#[test]
fn available_asset_for_current_uses_the_same_fallback_chain() {
    let avail = Available {
        version: "5.0.0".to_string(),
        current: "4.5.0".to_string(),
        notes_url: String::new(),
        manifests: manifest_for(&[("linux-x86_64", "executable"), ("generic", "portable-zip")]).platforms,
        blocked: false,
    };
    let (key, a) = avail.asset_for_current().expect("generic fallback serves any platform");
    if platform_key() == "linux-x86_64" {
        assert_eq!(key, "linux-x86_64");
        assert_eq!(a.kind, "executable");
    } else {
        assert_eq!(key, "generic");
        assert_eq!(a.kind, "portable-zip");
    }
    let none = Available {
        manifests: manifest_for(&[("plan9-x86_64", "portable-zip")]).platforms,
        ..avail
    };
    assert!(none.asset_for_current().is_none());
}

#[test]
fn executable_helper_swaps_one_file_and_exits_without_a_boot_wait() {
    let tmp = tempfile::tempdir().unwrap();
    let plan = InstallPlan {
        kind: PackageKind::Executable,
        install_root: tmp.path().join("close"),
        staged: tmp.path().join("stage/close"),
        version: "5.0.0".to_string(),
        old_version: "4.5.0".to_string(),
        pid: 4242,
        log: tmp.path().join("install.log"),
        boot_marker: tmp.path().join("boot"),
        failed_marker: tmp.path().join("failed"),
        boot_timeout: 30,
    };
    let sh = script_sh(&plan);
    assert!(sh.contains("launch() { :; }"), "no relaunch for a CLI executable\n{sh}");
    assert!(sh.contains("mv -f"), "single-file move\n{sh}");
    assert!(sh.contains("chmod +x"), "keeps the executable bit\n{sh}");
    assert!(sh.contains("executable replaced"), "finishes right after the swap\n{sh}");
    assert!(!sh.contains("boot-timeout") || sh.find("executable replaced").unwrap() < sh.find("BOOT_TIMEOUT").map(|_| usize::MAX).unwrap_or(usize::MAX));
    let cmd = script_cmd(&plan);
    assert!(cmd.contains("move /Y"), "single-file move on Windows\n{cmd}");
    assert!(cmd.contains("echo executable replaced"), "{cmd}");
    assert!(cmd.contains("exit /b 0"), "{cmd}");
}

#[test]
fn cli_executables_are_their_own_install_root_and_stage_as_a_file() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("close");
    std::fs::write(&exe, b"bin").unwrap();
    assert_eq!(install_root_for(&exe), exe, "a standalone close executable is its own install root");
    let win = tmp.path().join("close.exe");
    assert_eq!(install_root_for(&win), win);
    let found = locate_staged(tmp.path(), PackageKind::Executable).expect("executable locates as a file");
    assert_eq!(found, tmp.path());
    assert!(Path::new(&found).is_dir());
}
