//! RuntimeLocator — ONE place that finds the executables Close ships with.
//!
//! Python, Ollama, the `close` CLI and the `close-mcp` server are looked for by
//! several crates (`close-gui/src/server.rs`, `close-app/src/lib.rs`,
//! `close-core/src/ollama.rs`, `close-core/src/ast_scan.rs`). Each used to build
//! its own candidate list, and they disagreed:
//!
//! * `close-gui/src/server.rs` hard-coded `close.exe`, so on macOS the CLI
//!   launcher always reported "could not find close.exe" (audit B-07).
//! * Nothing searched the macOS bundle layout, where the executable lives in
//!   `Contents/MacOS/` and the resources in `Contents/Resources/` — a SIBLING
//!   directory, not a child.
//!
//! A [`RuntimeResolution`] never reports a bare "not found": it carries the list
//! of paths that were tried, so an error message can tell the user what to
//! install or where to put the binary.

use std::path::{Path, PathBuf};

/// Result of looking for one bundled executable.
#[derive(Debug, Clone, Default)]
pub struct RuntimeResolution {
    /// The executable, when found.
    pub path: Option<PathBuf>,
    /// Every candidate that was tried, in order. Always populated so callers can
    /// build an actionable error message.
    pub searched: Vec<PathBuf>,
}

impl RuntimeResolution {
    pub fn found(&self) -> bool {
        self.path.is_some()
    }

    /// Human-readable summary of where we looked, for error text.
    pub fn searched_summary(&self) -> String {
        self.searched
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Platform-suffixed executable file name (`close` → `close.exe` on Windows).
pub fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// Directory containing the running executable.
fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

/// Bundle / resource directories, in search order.
///
/// Covers, in this order:
///
/// 1. `<exe_dir>/` — flat layouts and the dev `target/release` dir.
/// 2. `<exe_dir>/resources/close-cli/` — the layout the Windows portable build
///    uses (`close-cli\close.exe` next to the app exe).
/// 3. `<exe_dir>/../Resources/close-cli/` — the macOS `.app` layout, where
///    `Contents/Resources` is a SIBLING of `Contents/MacOS`. This is the entry
///    the old hard-coded list was missing (audit B-07).
/// 4. `<exe_dir>/../close-cli/` — a staged bundle on any platform.
/// 5. `target/release` relative to the working directory and its parent — the
///    "I just ran cargo build" development case.
/// 6. `target/<triple>/release` for a cross-compiled dev build.
fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = exe_dir() {
        dirs.push(d.clone());
        dirs.push(d.join("resources").join("close-cli"));
        dirs.push(d.join("close-cli"));
        if let Some(parent) = d.parent() {
            // macOS bundle: Contents/MacOS -> Contents/Resources
            dirs.push(parent.join("Resources").join("close-cli"));
            dirs.push(parent.join("close-cli"));
        }
    }
    // v3.0.6 (P1): `cwd/target/release` used to be an unconditional candidate, so
    // running the app from any directory (a cloned repository, a downloaded
    // folder) would EXECUTE whatever that directory shipped as
    // `target/release/close`. That is the classic "the working directory is on
    // my PATH" mistake, made by the app itself.
    //
    // The dev-build candidates now exist only when THIS process was itself
    // started from a cargo target directory: the reason to look there is "I just
    // ran cargo build", and only a dev build can be that.
    if let Ok(cwd) = std::env::current_dir() {
        dirs.extend(dev_candidates(is_dev_build(), &cwd));
    }
    dirs.dedup();
    dirs
}

/// The compilation target triple, so a cross-compiled dev build is found too.
fn target_triple() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "x86_64-pc-windows-msvc"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64", not(target_env = "ohos")))]
    {
        "x86_64-unknown-linux-gnu"
    }
    // v1.1.4: ARM Windows, ARM Linux and HarmonyOS NEXT were missing, so a
    // cross-compiled dev build looked in target/unknown/release. Each entry is
    // the triple cargo/cross actually emits for that target shape.
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "aarch64-pc-windows-msvc"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64", not(target_env = "ohos")))]
    {
        "aarch64-unknown-linux-gnu"
    }
    // HarmonyOS NEXT: target_os = "linux" + target_env = "ohos". Testing
    // target_os = "ohos" would silently never match and fall back to "unknown".
    #[cfg(all(target_os = "linux", target_env = "ohos", target_arch = "aarch64"))]
    {
        "aarch64-unknown-linux-ohos"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
    )))]
    {
        "unknown"
    }
}

/// The development-build candidates for a given working directory.
///
/// `dev_build == false` (a packaged app) yields NOTHING: the working directory
/// is user data, never a place this app executes binaries from.
fn dev_candidates(dev_build: bool, cwd: &Path) -> Vec<PathBuf> {
    if !dev_build {
        return Vec::new();
    }
    let mut dirs = vec![cwd.join("target").join("release")];
    if let Some(parent) = cwd.parent() {
        dirs.push(parent.join("target").join("release"));
    }
    dirs.push(
        cwd.join("target")
            .join(target_triple())
            .join("release"),
    );
    dirs
}

/// Was this process started from a cargo target directory?
///
/// v3.0.6 (P1): the only reason to look in `./target/release` is a development
/// build, and a development build is recognisable from where the RUNNING binary
/// lives (`.../target/debug/close`, `.../target/<triple>/release/close`). A
/// packaged app never satisfies this, so a packaged app never executes a binary
/// out of the user's current directory.
fn is_dev_build() -> bool {
    let Some(dir) = exe_dir() else {
        return false;
    };
    // The exe dir itself is the profile dir (debug, release, <triple>/release),
    // so one level up is `target`.
    let profile_parent = dir.parent();
    profile_parent
        .and_then(|p| p.file_name())
        .map(|name| name.eq_ignore_ascii_case("target"))
        .unwrap_or(false)
        || dir
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .map(|name| name.eq_ignore_ascii_case("target"))
            .unwrap_or(false)
}

/// Look for an executable named `base` (without the platform extension).
///
/// v3.0.6 (P1): a candidate also has to be RUNNABLE. `is_file()` accepted a
/// data file with the right name, and the caller then tried to execute it and
/// reported a confusing spawn error from a path that was never an executable.
pub fn find_executable(base: &str) -> RuntimeResolution {
    let name = exe_name(base);
    let mut searched = Vec::new();
    for dir in search_dirs() {
        let candidate = dir.join(&name);
        if candidate.is_file() && is_executable(&candidate) {
            return RuntimeResolution {
                path: Some(candidate),
                searched,
            };
        }
        searched.push(candidate);
    }
    RuntimeResolution {
        path: None,
        searched,
    }
}

/// The `close` CLI.
pub fn close_cli() -> RuntimeResolution {
    find_executable("close")
}

/// The `close-mcp` server.
pub fn close_mcp() -> RuntimeResolution {
    find_executable("close-mcp")
}

/// The bundled `ollama` engine, if this build ships one.
pub fn ollama() -> RuntimeResolution {
    let mut res = find_executable("ollama");
    if res.found() {
        return res;
    }
    // Also accept `<bundle>/ollama/ollama[.exe]`.
    if let Some(d) = exe_dir() {
        for root in [d.clone(), d.join("resources")] {
            let candidate = root.join("ollama").join(exe_name("ollama"));
            // P2-75: a readable data file with the right name is not a runtime.
            if candidate.is_file() && is_executable(&candidate) {
                res.path = Some(candidate);
                return res;
            }
            res.searched.push(candidate);
        }
    }
    res
}

/// The bundled Python interpreter, if this build ships one.
pub fn python() -> RuntimeResolution {
    let mut res = RuntimeResolution::default();
    if let Some(d) = exe_dir() {
        for root in [d.clone(), d.join("resources"), d.join("..").join("Resources")] {
            let dir = root.join("python");
            let candidates = if cfg!(windows) {
                vec![dir.join("python.exe")]
            } else {
                vec![dir.join("bin").join("python3"), dir.join("bin").join("python")]
            };
            for c in candidates {
                // P2-75: require the executable bit, like find_executable does.
                if is_executable(&c) {
                    res.path = Some(c);
                    return res;
                }
                res.searched.push(c);
            }
        }
    }
    res
}

/// Whether `path` looks runnable on this platform (used for diagnostics only).
pub fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exe_name_follows_platform() {
        if cfg!(windows) {
            assert_eq!(exe_name("close"), "close.exe");
        } else {
            assert_eq!(exe_name("close"), "close");
        }
    }

    #[test]
    fn target_triple_is_known_for_every_declared_target_shape() {
        // "unknown" is a compile-safety fallback, not a support claim: a target
        // we do claim must never take it, or its dev build is never found.
        if cfg!(any(target_os = "macos", target_os = "windows", target_os = "linux")) {
            assert_ne!(
                target_triple(),
                "unknown",
                "a declared target must have a dev-build triple"
            );
        }
    }

    #[test]
    fn search_dirs_include_macos_bundle_resources() {
        // The macOS `.app` puts resources in a SIBLING of MacOS/. A candidate
        // list without `../Resources` is exactly bug B-07.
        let dirs = search_dirs();
        let joined: Vec<String> = dirs.iter().map(|d| d.to_string_lossy().to_string()).collect();
        assert!(
            joined.iter().any(|d| d.contains("Resources") && d.contains("close-cli")),
            "must search <exe_dir>/../Resources/close-cli, got {joined:?}"
        );
    }

    #[test]
    fn missing_executable_reports_where_it_looked() {
        let res = find_executable("close-this-binary-does-not-exist-xyz");
        assert!(!res.found());
        assert!(!res.searched.is_empty(), "searched list must not be empty");
        assert!(!res.searched_summary().is_empty());
    }

    #[test]
    fn resolution_error_text_never_names_close_exe_on_macos() {
        // B-07: the message must not tell a macOS user to look for close.exe.
        let res = close_cli();
        if !res.found() && !cfg!(windows) {
            let msg = format!("Could not find the close CLI in: {}", res.searched_summary());
            assert!(!msg.contains("close.exe"));
        }
    }
    // ---- v3.0.6 P1: the working directory is not a binary source ----------

    /// A packaged app must not look for `close` under the user's current
    /// directory: doing so executes whatever a cloned repo ships.
    #[test]
    fn a_packaged_app_never_searches_the_working_directory() {
        let cwd = Path::new("/Users/me/cloned-repo");
        assert!(
            dev_candidates(false, cwd).is_empty(),
            "only a dev build may look in ./target/release"
        );
        let dev = dev_candidates(true, cwd);
        assert!(
            dev.iter().any(|d| d.ends_with("target/release")),
            "a dev build still finds its own target/release: {dev:?}"
        );
    }

    /// And only RUNNABLE candidates are returned: a data file with the right
    /// name is not an executable.
    #[test]
    fn a_candidate_must_be_executable_not_just_present() {
        let dir = std::env::temp_dir().join(format!("close_loc_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("not-a-program");
        std::fs::write(&file, b"#!/bin/sh exit 0").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(!is_executable(&file), "mode 0644 is not runnable");
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(is_executable(&file), "mode 0755 is runnable");
        }
        #[cfg(not(unix))]
        {
            assert!(is_executable(&file));
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-75: the bundled ollama/python fallbacks only checked is_file(); a
    /// non-executable file with the right name was returned as "found".
    #[cfg(unix)]
    #[test]
    fn p2_75_bundled_runtime_candidates_must_be_executable() {
        use std::os::unix::fs::PermissionsExt;
        let Some(d) = exe_dir() else { return };
        let bundle = d.join("python");
        let py3 = bundle.join("bin").join("python3");
        let py = bundle.join("bin").join("python");
        if bundle.exists() || py3.exists() || py.exists() {
            return; // never clobber a real bundled runtime
        }
        std::fs::create_dir_all(py3.parent().unwrap()).unwrap();
        std::fs::write(&py3, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&py3, std::fs::Permissions::from_mode(0o644)).unwrap();
        let res = python();
        let _ = std::fs::remove_dir_all(&bundle);
        assert!(res.path.is_none(), "non-executable bundled python returned: {:?}", res.path);

        let oll = d.join("ollama");
        let zed = oll.join("ollama");
        if !find_executable("ollama").found() && !oll.exists() {
            std::fs::create_dir_all(&oll).unwrap();
            std::fs::write(&zed, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&zed, std::fs::Permissions::from_mode(0o644)).unwrap();
            let res = ollama();
            let _ = std::fs::remove_dir_all(&oll);
            assert!(res.path.is_none(), "non-executable bundled ollama returned: {:?}", res.path);
        }
    }
}
