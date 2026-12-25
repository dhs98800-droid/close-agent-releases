//! Build-manifest validation (v1.0.95, audit BUG-04 and BUG-11).
//!
//! The build inputs are data files, so nothing type-checks them. These tests are
//! the only thing standing between a typo and a release that silently stages the
//! wrong binary — or, as happened before 1.0.95, a `targets.toml` that declared
//! two targets as `default` at once while `build.sh` ignored the field entirely.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn read(rel: &str) -> String {
    let p = repo().join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn targets() -> toml::Value {
    let raw = read("build/targets.toml");
    toml::from_str(&raw).expect("build/targets.toml must be valid TOML")
}

fn manifest() -> toml::Value {
    let raw = read("build/runtime-manifest.toml");
    toml::from_str(&raw).expect("build/runtime-manifest.toml must be valid TOML")
}

fn target_list() -> Vec<toml::Value> {
    targets()
        .get("target")
        .and_then(|t| t.as_array())
        .expect("targets.toml needs [[target]] entries")
        .clone()
}

fn field<'a>(t: &'a toml::Value, key: &str) -> &'a str {
    t.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

/// `[workspace.package] version` — the only authoritative release number.
fn workspace_version() -> String {
    let raw = read("Cargo.toml");
    let mut in_package = false;
    for line in raw.lines() {
        let s = line.trim();
        if s.starts_with('[') {
            in_package = s == "[workspace.package]";
            continue;
        }
        if in_package {
            if let Some(rest) = s.strip_prefix("version") {
                if let Some(v) = rest.trim().strip_prefix('=') {
                    return v.trim().trim_matches('"').to_string();
                }
            }
        }
    }
    panic!("Cargo.toml has no [workspace.package] version");
}

/// (target, resource name) -> version, straight from the manifest.
fn manifest_versions() -> BTreeMap<(String, String), String> {
    let mut out = BTreeMap::new();
    for e in manifest()
        .get("runtime")
        .and_then(|r| r.as_array())
        .expect("runtime entries")
    {
        let target = e.get("target").and_then(|v| v.as_str()).unwrap_or("");
        let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let version = e.get("version").and_then(|v| v.as_str()).unwrap_or("");
        out.insert((target.to_string(), name.to_string()), version.to_string());
    }
    out
}

#[test]
fn every_target_is_well_formed_and_unique() {
    let doc = targets();
    let list = doc
        .get("target")
        .and_then(|t| t.as_array())
        .expect("targets.toml needs [[target]] entries");

    let mut ids = BTreeSet::new();
    for t in list {
        let id = t.get("id").and_then(|v| v.as_str()).unwrap_or("");
        assert!(!id.is_empty(), "every [[target]] needs a non-empty id");

        let rd = t.get("runtime_dir").and_then(|v| v.as_str()).unwrap_or("");
        assert!(!rd.is_empty(), "target {id} needs a runtime_dir");

        let os = t.get("os").and_then(|v| v.as_str()).unwrap_or("");
        let arch = t.get("arch").and_then(|v| v.as_str()).unwrap_or("");
        assert!(!os.is_empty() && !arch.is_empty(), "target {id} needs os and arch");

        assert!(ids.insert(id.to_string()), "duplicate target id: {id}");
    }
    assert!(!ids.is_empty(), "no targets declared");
}

/// audit BUG-11: `defaults` must not contradict each other.
///
/// The field was removed in favour of host auto-detection; if it ever comes back
/// it may describe at most one target.
#[test]
fn at_most_one_target_may_be_default() {
    let doc = targets();
    let list = doc
        .get("target")
        .and_then(|t| t.as_array())
        .expect("targets.toml needs [[target]] entries");

    let defaults: Vec<&str> = list
        .iter()
        .filter(|t| t.get("default").and_then(|v| v.as_bool()).unwrap_or(false))
        .filter_map(|t| t.get("id").and_then(|v| v.as_str()))
        .collect();

    assert!(
        defaults.len() <= 1,
        "at most one target may set `default = true`, found {}: {:?}",
        defaults.len(),
        defaults
    );
}

#[test]
fn every_manifest_entry_points_at_a_declared_target() {
    let tdoc = targets();
    let declared: BTreeSet<String> = tdoc
        .get("target")
        .and_then(|t| t.as_array())
        .expect("targets")
        .iter()
        .filter_map(|t| t.get("id").and_then(|v| v.as_str()))
        .map(|s| s.to_string())
        .collect();

    let mdoc = manifest();
    let entries = mdoc
        .get("runtime")
        .and_then(|r| r.as_array())
        .expect("runtime-manifest.toml needs [[runtime]] entries");

    for e in entries {
        let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("");
        assert!(!name.is_empty(), "every [[runtime]] needs a name");

        let target = e.get("target").and_then(|v| v.as_str()).unwrap_or("");
        // v1.0.97: "*" means "every declared target" (the tokenizer vocabulary is
        // platform-independent). Anything else must name a real target, which is
        // what this assertion exists to catch — a typo silently disables a
        // resource because no lock will ever mention it.
        assert!(
            target == "*" || declared.contains(target),
            "runtime entry {name} targets '{target}', which build/targets.toml does not declare"
        );

        assert!(
            e.get("version").and_then(|v| v.as_str()).is_some(),
            "runtime entry {name} needs a version string"
        );
        assert!(
            e.get("required").and_then(|v| v.as_bool()).is_some(),
            "runtime entry {name} needs an explicit `required`"
        );
        assert!(
            !e.get("dest").and_then(|v| v.as_str()).unwrap_or("").is_empty(),
            "runtime entry {name} needs a dest"
        );
    }
}

/// audit BUG-04: every target with manifest entries must have a lock file, and
/// the lock must describe exactly the resources the manifest lists for it.
#[test]
fn every_target_with_resources_has_a_matching_runtime_lock() {
    let mdoc = manifest();
    let entries = mdoc
        .get("runtime")
        .and_then(|r| r.as_array())
        .expect("runtime entries");

    // Declared target ids, so a "*" entry can be expanded into one lock
    // expectation per platform instead of looking for a file literally named
    // `*.json` (which a previous generator bug happened to create, hiding this).
    let declared: Vec<String> = targets()
        .get("target")
        .and_then(|t| t.as_array())
        .expect("targets")
        .iter()
        .filter_map(|t| t.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .collect();
    assert!(!declared.is_empty(), "targets.toml declares no targets");

    let versions = manifest_versions();
    let ws_version = workspace_version();
    let mut by_target: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in entries {
        let target = e.get("target").and_then(|v| v.as_str()).unwrap_or("");
        let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if target == "*" {
            for t in &declared {
                by_target.entry(t.clone()).or_default().insert(name.to_string());
            }
            continue;
        }
        by_target.entry(target.to_string()).or_default().insert(name.to_string());
    }

    // runtime_dir comes from targets.toml, not from the file name: they are the
    // same today, but a lock that points at another platform's payload directory
    // would stage the wrong binaries and only fail after install.
    let dirs: BTreeMap<String, String> = target_list()
        .iter()
        .map(|t| (field(t, "id").to_string(), field(t, "runtime_dir").to_string()))
        .collect();

    for (target, names) in by_target {
        let rel = format!("build/runtime-lock/{target}.json");
        let path = repo().join(&rel);
        assert!(
            path.is_file(),
            "missing {rel}: every target with runtime resources needs a lock \
             (scripts/generate-runtime-lock.py writes them)"
        );

        let raw = std::fs::read_to_string(&path).expect("lock readable");
        let doc: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("{rel} must be valid JSON: {e}"));

        assert_eq!(doc["schema"], 1, "{rel}: unexpected schema");
        assert_eq!(doc["target"], target, "{rel}: target field disagrees with the file name");
        assert_eq!(
            doc["runtime_dir"].as_str().unwrap_or(""),
            dirs.get(&target).map(String::as_str).unwrap_or(""),
            "{rel}: runtime_dir disagrees with build/targets.toml"
        );

        let locked: BTreeSet<String> = doc["resources"]
            .as_array()
            .unwrap_or_else(|| panic!("{rel}: resources must be an array"))
            .iter()
            .map(|r| r["name"].as_str().unwrap_or("").to_string())
            .collect();

        assert_eq!(
            locked, names,
            "{rel} and the manifest disagree about which resources {target} needs"
        );

        for r in doc["resources"].as_array().expect("resources") {
            let name = r["name"].as_str().unwrap_or("");
            assert!(
                r["dest"].as_str().map(|d| !d.is_empty()).unwrap_or(false),
                "{rel}: resource {name} needs a dest"
            );
            // url/sha256 may be empty in the source ZIP; that is what
            // CLOSE_REQUIRE_PINNED exists for. Their *type* must still be right.
            assert!(r["url"].is_string(), "{rel}: resource {name} url must be a string");
            assert!(r["sha256"].is_string(), "{rel}: resource {name} sha256 must be a string");

            // v1.1.3 (task D): the lock must agree with the manifest on the
            // WHOLE triple, not just the name. Every `close-cli` entry in every
            // lock said 1.0.107 while the manifest said 1.1.3, and the name-only
            // comparison was happy. A release notes a version; a stale one lies.
            let expected = versions
                .get(&(target.clone(), name.to_string()))
                .unwrap_or_else(|| panic!("{rel}: resource {name} vanished from the manifest"));
            assert_eq!(
                r["version"].as_str().unwrap_or(""),
                expected,
                "{rel}: resource {name} version disagrees with the manifest"
            );
        }

        // release is copied from Cargo.toml by the generator; a lock from an
        // older release means somebody edited files by hand.
        assert_eq!(
            doc["release"].as_str().unwrap_or(""),
            ws_version,
            "{rel}: release field disagrees with Cargo.toml"
        );
    }
}

/// The two halves of the downloader (bash + PowerShell) must both exist, so a
/// source ZIP is usable on Windows without a bash.
#[test]
fn both_downloader_scripts_are_shipped() {
    for rel in [
        "scripts/fetch-runtime-resources.sh",
        "scripts/fetch-runtime-resources.ps1",
    ] {
        let p = repo().join(rel);
        assert!(p.is_file(), "missing {rel}");
        let body = std::fs::read_to_string(&p).expect("readable");
        assert!(
            body.contains("runtime-manifest.toml"),
            "{rel} must read the shared manifest — a per-platform dependency list is forbidden"
        );
    }
}

/// v1.1.3 (task D): the four fields `build.sh` / `build.ps1` now READ from
/// targets.toml (`kind`, `triple`, `tauri_os`, `runtime_profile`) used to live in
/// a `case` statement inside each script. Two copies drift: the first new target
/// added to one place built the wrong triple from the other. These fields are the
/// contract, so they are asserted rather than trusted.
#[test]
fn every_target_declares_kind_triple_and_runtime_profile() {
    let list = target_list();
    assert!(!list.is_empty(), "no targets declared");

    let mut triples = BTreeSet::new();
    let declared: BTreeSet<String> = list.iter().map(|t| field(t, "id").to_string()).collect();

    for t in &list {
        let id = field(t, "id");
        let kind = field(t, "kind");
        let triple = field(t, "triple");
        let profile = field(t, "runtime_profile");
        let os = field(t, "os");
        let arch = field(t, "arch");
        let tauri_os = field(t, "tauri_os");

        assert!(
            matches!(kind, "tauri" | "sidecar"),
            "target {id}: kind must be \"tauri\" or \"sidecar\", got {kind:?}"
        );
        assert!(matches!(profile, "python" | "none"),
            "target {id}: runtime_profile must be \"python\" or \"none\", got {profile:?}");
        assert!(!triple.is_empty(), "target {id}: triple must be set (build.sh reads it)");

        // The triple must actually describe this target: a copy-pasted block
        // that still says aarch64-apple-darwin is the exact mistake this catches.
        assert!(triple.contains(arch), "target {id}: triple {triple} does not contain arch {arch}");
        let os_token = match os {
            "macos" => "apple-darwin",
            "windows" => "windows",
            "linux" => "linux",
            "harmonyos" => "linux-ohos",
            other => panic!("target {id}: unknown os {other:?}"),
        };
        assert!(triple.contains(os_token), "target {id}: triple {triple} does not contain {os_token}");

        if kind == "sidecar" {
            assert_eq!(tauri_os, "none",
                "target {id}: a sidecar target has no Tauri platform config");
            assert_eq!(field(t, "bundle_output"), "hap",
                "target {id}: a sidecar target is packaged by its own toolchain");
            assert_eq!(profile, "none",
                "target {id}: a sidecar target cannot promise a bundled CPython");
        } else {
            assert!(matches!(tauri_os, "macos" | "windows" | "linux"),
                "target {id}: tauri target needs tauri_os macos|windows|linux, got {tauri_os:?}");
        }

        assert!(triples.insert(triple.to_string()), "duplicate triple {triple}");

        // Bidirectional: every declared target has a lock, not just the ones the
        // manifest happens to mention today.
        let lock = format!("build/runtime-lock/{id}.json");
        assert!(repo().join(&lock).is_file(), "missing {lock} for target {id}");
    }
    assert!(declared.contains("linux-aarch64") && declared.contains("harmonyos-arm64"));
}

/// The gate in `build.sh` refuses an unverified target precisely because its
/// bundle would ship with no runtime. `verified = false` is therefore only
/// honest when the target either declares a required python payload anyway
/// (drafted, not yet proven) or opts out explicitly with `runtime_profile = "none"`.
#[test]
fn an_unverified_target_must_declare_a_runtime() {
    let mut python_required: BTreeSet<String> = BTreeSet::new();
    for e in manifest()
        .get("runtime")
        .and_then(|r| r.as_array())
        .expect("runtime entries")
    {
        let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let target = e.get("target").and_then(|v| v.as_str()).unwrap_or("");
        let required = e.get("required").and_then(|v| v.as_bool()).unwrap_or(false);
        if name == "python" && required {
            python_required.insert(target.to_string());
        }
    }

    for t in &target_list() {
        let id = field(t, "id");
        let verified = t.get("verified").and_then(|v| v.as_bool()).unwrap_or(false);
        let profile = field(t, "runtime_profile");
        let has_runtime = python_required.contains(id);

        if verified {
            assert!(
                has_runtime,
                "target {id} is verified = true but the manifest declares no required \
                 python payload for it: a shipped target with runtime_profile = \"{profile}\" \
                 must stage its interpreter, or be marked verified = false"
            );
        } else {
            assert!(
                profile == "none" || has_runtime,
                "target {id} is verified = false and declares no runtime: add a required \
                 python entry to build/runtime-manifest.toml, or set \
                 runtime_profile = \"none\" to say out loud that the core runs without one"
            );
        }
    }
}


/// v3.0.6 (BLD-002): no `source` may name a path from somebody's machine.
///
/// A build that needs a local payload used to EDIT this tracked file -
/// `source = "dir:/tmp/r21-python"` - build, and rely on remembering to put it
/// back. A release tree was found carrying exactly that value, which is both a
/// personal path in a "neutral" source package and a build nobody else could
/// reproduce. `CLOSE_RUNTIME_SOURCE_<NAME>` is the supported override precisely
/// so the committed manifest never has to hold one.
#[test]
fn no_manifest_source_names_a_path_from_a_build_machine() {
    let entries = manifest();
    let entries = entries
        .get("runtime")
        .and_then(|r| r.as_array())
        .expect("runtime entries");
    // Split so this file does not itself contain the literals it forbids:
    // scripts/verify-source-package.py scans the neutral package for a personal
    // absolute path and would (rightly) flag a test that spells one out.
    let personal = [
        concat!("/us", "ers/"),
        concat!("/ho", "me/"),
        concat!("/tm", "p/"),
        concat!("/private/tm", "p/"),
        concat!("/var/fol", "ders/"),
        concat!("c:\\us", "ers\\"),
    ];
    for e in entries {
        let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let source = e.get("source").and_then(|v| v.as_str()).unwrap_or("");
        let lower = source.to_lowercase();
        for bad in personal {
            assert!(
                !lower.contains(bad),
                "build/runtime-manifest.toml: resource {name} has source = {source:?}, which is a \
                 path on one machine. Use CLOSE_RUNTIME_SOURCE_{} = ... in the environment instead \
                 (build.sh / build.ps1 both honour it).",
                name.to_uppercase().replace('-', "_")
            );
        }
    }
}

/// v3.0.6 (BLD-004): when a lock carries a digest, it must be the one the
/// manifest pins.
///
/// The manifest is the pin (check-pin.py reads it); the lock is the fetch recipe
/// (url/size), and a NEUTRAL SOURCE PACKAGE ships it with those fields emptied -
/// scripts/package-source.sh does that on purpose, because a resolved download
/// address does not belong in a package that carries no binaries. So an empty
/// lock digest is not an error; a DIFFERENT one is: one of the two files is
/// then lying, and the release machine is the one that finds out late.
///
/// All seven targets once carried the macOS arm64 Python digest, which is the
/// mistake this test sits next to; `scripts/check-pin.py` also refuses a digest
/// shared by two targets that name different upstream archives.
#[test]
fn every_lock_digest_agrees_with_the_manifest() {
    let entries = manifest();
    let mut checked = 0;
    for e in entries
        .get("runtime")
        .and_then(|r| r.as_array())
        .expect("runtime entries")
    {
        let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let target = e.get("target").and_then(|v| v.as_str()).unwrap_or("");
        let source = e.get("source").and_then(|v| v.as_str()).unwrap_or("");
        let sha = e.get("sha256").and_then(|v| v.as_str()).unwrap_or("");
        if source == "bundled" || sha.is_empty() || target == "*" {
            continue;
        }
        let rel = format!("build/runtime-lock/{target}.json");
        let raw = read(&rel);
        let doc: serde_json::Value = serde_json::from_str(&raw).expect("lock json");
        let locked = doc["resources"]
            .as_array()
            .expect("resources")
            .iter()
            .find(|r| r["name"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("{rel}: resource {name} vanished"));
        let lock_sha = locked["sha256"].as_str().unwrap_or("");
        if lock_sha.is_empty() {
            continue; // a neutral source package empties it; that is allowed
        }
        assert_eq!(
            lock_sha, sha,
            "{rel}: resource {name} pins a different digest than the manifest \
             (run scripts/generate-runtime-lock.py)"
        );
        checked += 1;
    }
    // A neutral source package ships every lock with url/sha256 emptied
    // (scripts/package-source.sh) and scripts/verify-source-package.py refuses
    // a package that keeps one, so that tree has no pin to compare. The vacuity
    // guard therefore only fires when the tree does pin something somewhere: a
    // lock that carries a digest the manifest no longer knows about means the
    // pin moved out of the manifest, which is what this test exists to catch.
    assert!(
        checked > 0 || !any_lock_carries_a_digest(),
        "no lock carries a digest while the tree pins one - the agreement this test checks is vacuous"
    );
}

/// True when at least one `build/runtime-lock/*.json` pins a digest.
///
/// The manifest is the pin; the locks are resolved per-target answers that a
/// neutral source package empties wholesale. When nothing anywhere carries a
/// digest there is nothing to disagree about.
fn any_lock_carries_a_digest() -> bool {
    let dir = repo().join("build/runtime-lock");
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return false,
    };
    for entry in entries.filter_map(|e| e.ok()) {
        if entry.path().extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let raw = match std::fs::read_to_string(entry.path()) {
            Ok(r) => r,
            Err(_) => continue,
        };
        let doc: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(d) => d,
            Err(_) => continue,
        };
        if let Some(resources) = doc["resources"].as_array() {
            if resources
                .iter()
                .any(|r| !r["sha256"].as_str().unwrap_or("").is_empty())
            {
                return true;
            }
        }
    }
    false
}
/// A lock file left behind for a target that was renamed or removed is worse
/// than no lock: `build.sh` would read a resolved answer for a platform it no
/// longer builds. The reverse direction (declared target, no lock) is asserted
/// in `every_target_declares_kind_triple_and_runtime_profile`.
#[test]
fn no_lock_file_describes_an_undeclared_target() {
    let declared: BTreeSet<String> = target_list()
        .iter()
        .map(|t| field(t, "id").to_string())
        .collect();

    let dir = repo().join("build/runtime-lock");
    let mut seen = 0;
    for entry in std::fs::read_dir(&dir).expect("build/runtime-lock must exist") {
        let path = entry.expect("readable dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        seen += 1;
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("lock readable"))
                .unwrap_or_else(|e| panic!("{}: invalid JSON: {e}", path.display()));
        let target = doc["target"].as_str().unwrap_or("");
        assert!(
            declared.contains(target),
            "{}: describes target {target:?}, which build/targets.toml does not declare              (rename the file or delete it)",
            path.display()
        );
    }
    assert!(seen > 0, "no lock files found at all");
}
