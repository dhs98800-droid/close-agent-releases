//! The `close` PATH launcher, installed by the desktop app on first launch.
//!
//! The launch contract (`docs/CLI-LAUNCH-PLAN.md` §5) gives each entry point
//! exactly one meaning. The split is physical rather than inferred: the icon
//! runs `close-app` through LaunchServices, and typing `close` runs this shell
//! script, which execs the CLI binary inside the bundle. Nothing here inspects
//! a tty or `argv[0]` to guess intent — the mistake that made every typo open
//! the TUI.
//!
//! [`install_into`] and [`uninstall_from`] take explicit paths so the whole
//! thing is exercised against a temp directory instead of the real home.

use std::io;
use std::path::{Path, PathBuf};

/// The launcher itself. Single source of truth: this exact file is both
/// installed to disk and kept in the repository as `scripts/close-launcher.sh`.
pub const SHIM: &str = include_str!("../../scripts/close-launcher.sh");

pub const MARKER_BEGIN: &str = "# >>> close >>>";
pub const MARKER_END: &str = "# <<< close <<<";

const SHIM_NAME: &str = "close";

/// Shell profile that carries the PATH block, per platform.
pub fn profile_name() -> &'static str {
    if crate::platform::Os::current().is_macos() {
        ".zprofile"
    } else {
        ".profile"
    }
}

/// Absolute path of the shell profile that carries the PATH block, if a home
/// directory can be resolved.
pub fn profile_path() -> Option<PathBuf> {
    home_dir().map(|h| h.join(profile_name()))
}

/// Marks the machine-readable line that records how many newlines the installer
/// put in front of the block. Uninstall removes exactly that many, which is what
/// makes a byte-for-byte restore possible when the profile ends without a
/// newline or with more than one. Guessing with an `ends_with("\n\n")` loop got
/// both of those one newline wrong.
pub const SEP_PREFIX: &str = "# close-install: separator-newlines=";

/// The PATH block, with `{sep}` filled in by [`block_for`]. Bracketed by the
/// markers so uninstall can find it again without pattern-matching loose text,
/// and so a user can delete it by hand.
const BLOCK_TEMPLATE: &str = r#"# >>> close >>>
# close-install: separator-newlines={sep}
# Added by Close Agent: puts the `close` CLI on PATH.
# Delete this block (or uninstall the app) to undo.
case ":$PATH:" in
  *":$HOME/.local/bin:"*) ;;
  *) PATH="$HOME/.local/bin:$PATH" ;;
esac
export PATH
# <<< close <<<
"#;

fn block_for(separator_newlines: usize) -> String {
    BLOCK_TEMPLATE.replace("{sep}", &separator_newlines.to_string())
}

/// What an install/uninstall actually did, so `close doctor` (P1) can report it
/// instead of claiming success blindly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Created,
    Updated,
    Unchanged,
    Removed,
    Absent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub shim: Change,
    pub path_block: Change,
    pub shim_path: PathBuf,
    pub profile_path: PathBuf,
}

/// Install the launcher and make sure the shell profile puts it on PATH.
///
/// Idempotent: an unchanged shim is not rewritten, and an existing marker block
/// is never duplicated. Nothing else in the profile is touched.
pub fn install_into(bin_dir: &Path, profile: &Path) -> io::Result<Report> {
    std::fs::create_dir_all(bin_dir)?;
    let shim_path = bin_dir.join(SHIM_NAME);
    let shim = match std::fs::read_to_string(&shim_path) {
        Ok(existing) if existing == SHIM => Change::Unchanged,
        Ok(_) => {
            write_shim(&shim_path)?;
            Change::Updated
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            write_shim(&shim_path)?;
            Change::Created
        }
        Err(e) => return Err(e),
    };
    let path_block = ensure_block(profile)?;
    Ok(Report {
        shim,
        path_block,
        shim_path,
        profile_path: profile.to_path_buf(),
    })
}

/// Undo [`install_into`]: remove the shim and our marker block, leaving every
/// other line of the profile byte-for-byte as it was.
pub fn uninstall_from(bin_dir: &Path, profile: &Path) -> io::Result<Report> {
    let shim_path = bin_dir.join(SHIM_NAME);
    let shim = match std::fs::remove_file(&shim_path) {
        Ok(()) => Change::Removed,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Change::Absent,
        Err(e) => return Err(e),
    };
    let path_block = match std::fs::read_to_string(profile) {
        // P2-73: only a standalone marker line means our block exists; a
        // string that merely CONTAINS the marker text is not something
        // strip_block (line-exact) could remove.
        Ok(text) if has_marker_line(&text) => {
            write_text(profile, &strip_block(&text))?;
            Change::Removed
        }
        Ok(_) => Change::Absent,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Change::Absent,
        Err(e) => return Err(e),
    };
    Ok(Report {
        shim,
        path_block,
        shim_path,
        profile_path: profile.to_path_buf(),
    })
}

/// `<bundle>.app/Contents/MacOS/close-app` → `<bundle>.app`. Pure, so the
/// resolution rules are testable without a real bundle on disk.
pub fn app_bundle_from_exe(exe: &Path) -> Option<PathBuf> {
    let app = exe.ancestors().nth(3)?;
    if app.extension().is_some_and(|e| e == "app") {
        Some(app.to_path_buf())
    } else {
        None
    }
}

/// Record which bundle the launcher should exec, so moving the app does not
/// break the `close` command. `None` when there is no `$HOME` to write under.
pub fn write_app_pointer(app: &Path) -> io::Result<Option<PathBuf>> {
    let Some(dir) = config_dir() else {
        return Ok(None);
    };
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("launcher.json");
    // P2-74: hand-formatting the path produced invalid JSON for a path with a
    // quote or backslash. Serialise through serde_json instead.
    let body = format!("{}\n", serde_json::json!({ "app": app.to_string_lossy() }));
    write_text(&path, &body)?;
    Ok(Some(path))
}

/// The real thing: `~/.local/bin/close` plus the profile block.
///
/// v5.3.1 (B-11): macOS installs the bundle shim (it execs the CLI inside the
/// .app) and records the bundle pointer. Other Unix targets install a small
/// exec shim that points at the running `close` binary and add the same PATH
/// block to `~/.profile`. Windows has no shell profile to edit, so PATH
/// placement belongs to the package/installer and this returns `Ok(None)`.
pub fn ensure_installed() -> io::Result<Option<Report>> {
    #[cfg(target_os = "macos")]
    {
        let home = home_dir()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
        let bin_dir = home.join(".local").join("bin");
        let report = install_into(&bin_dir, &home.join(profile_name()))?;
        if let Ok(exe) = std::env::current_exe() {
            if let Some(app) = app_bundle_from_exe(&exe) {
                write_app_pointer(&app)?;
            }
        }
        Ok(Some(report))
    }
    #[cfg(not(target_os = "macos"))]
    {
        #[cfg(unix)]
        {
            let home = home_dir().ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "home directory is not set")
            })?;
            let bin_dir = home.join(".local").join("bin");
            let report = install_exec_shim_into(&bin_dir, &home.join(profile_name()))?;
            Ok(Some(report))
        }
        #[cfg(not(unix))]
        {
            Ok(None)
        }
    }
}

/// Unix, non-macOS: a PATH shim that execs the real `close` binary.
// Compiled on every unix target so the tests below run on the macOS dev
// machines too; ensure_installed() only calls it outside macOS.
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[cfg(unix)]
fn install_exec_shim_into(bin_dir: &Path, profile: &Path) -> io::Result<Report> {
    std::fs::create_dir_all(bin_dir)?;
    let shim_path = bin_dir.join(SHIM_NAME);
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(SHIM_NAME));
    let quoted = exe.to_string_lossy().replace('\'', "'\\''");
    let body = format!(
        "#!/bin/sh\n# close PATH shim installed by Close Agent.\nexec '{quoted}' \"$@\"\n"
    );
    let shim = match std::fs::read_to_string(&shim_path) {
        Ok(existing) if existing == body => Change::Unchanged,
        Ok(_) => {
            write_shim_text(&shim_path, &body)?;
            Change::Updated
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            write_shim_text(&shim_path, &body)?;
            Change::Created
        }
        Err(e) => return Err(e),
    };
    let path_block = ensure_block(profile)?;
    Ok(Report {
        shim,
        path_block,
        shim_path,
        profile_path: profile.to_path_buf(),
    })
}

/// USERPROFILE (Windows) / HOME (POSIX), absolute, never relative.
///
/// v5.3.1 (B-11): same variable order and absolute-only rule as AppPaths,
/// but keeps the original Option contract: when no absolute home is set this
/// returns None so installers fail with their "home directory is not set"
/// error instead of silently writing a shim or profile into the cwd.
fn home_dir() -> Option<PathBuf> {
    home_dir_from(
        std::env::var_os("USERPROFILE"),
        std::env::var_os("HOME"),
    )
}

/// Pure selection rule behind home_dir(), testable without touching env.
fn home_dir_from(
    profile: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    [profile, home].into_iter().flatten().find_map(|raw| {
        if raw.to_string_lossy().trim().is_empty() {
            return None;
        }
        let path = PathBuf::from(raw);
        path.is_absolute().then_some(path)
    })
}

fn config_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("close"));
        }
    }
    home_dir().map(|h| h.join(".config").join("close"))
}

fn write_shim(path: &Path) -> io::Result<()> {
    write_shim_text(path, SHIM)
}

/// Write a shell shim body atomically and mark it executable on Unix.
fn write_shim_text(path: &Path, body: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_text(path, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// Write `text` to `path` atomically.
///
/// The file is built beside the target and renamed into place, so an interrupted
/// write (crash, power loss, full disk) can never leave a truncated `.zprofile`
/// — the previous content survives until the new one is complete. A dotfile is
/// often a symlink into a version-controlled directory, so a link is written
/// through to its target rather than replaced by a regular file.
fn write_text(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;

    let target = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mode = std::fs::metadata(&target).ok().map(|m| m.permissions());

    let tmp = target.with_extension(format!("close-tmp-{}", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    if let Some(perms) = mode {
        std::fs::set_permissions(&tmp, perms)?;
    }
    match std::fs::rename(&tmp, &target) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// P2-73: the marker counts only when it is a line of its own (the same
/// predicate strip_block removes by), never a substring inside other text.
fn has_marker_line(text: &str) -> bool {
    text.lines().any(|line| line.trim_end() == MARKER_BEGIN)
}

fn ensure_block(profile: &Path) -> io::Result<Change> {
    let existing = match std::fs::read_to_string(profile) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    if has_marker_line(&existing) {
        return Ok(Change::Unchanged);
    }
    // How many newlines separate the user's last line from our block: none when
    // the profile is new, one when it already ends cleanly, two when the last
    // line still needs terminating. The count goes into the block so uninstall
    // can take it back off instead of guessing.
    let separator = if existing.is_empty() {
        0
    } else if existing.ends_with('\n') {
        1
    } else {
        2
    };
    let mut out = existing.clone();
    for _ in 0..separator {
        out.push('\n');
    }
    out.push_str(&block_for(separator));
    write_text(profile, &out)?;
    Ok(if existing.is_empty() {
        Change::Created
    } else {
        Change::Updated
    })
}

/// Remove the marker block and exactly the newlines `ensure_block` put in front
/// of it. A foreign block such as `# >>> close-other >>>` is left alone.
fn strip_block(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut inside = false;
    let mut found = false;
    let mut closed = false;
    let mut separator = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end();
        if !inside {
            if trimmed == MARKER_BEGIN {
                inside = true;
                found = true;
                continue;
            }
            out.push_str(line);
        } else if trimmed == MARKER_END {
            inside = false;
            closed = true;
            // P2-72: remove the separator newlines HERE, while `out` still ends
            // at the text before the block. Popping after the loop removed them
            // from the end of any user lines appended AFTER the block instead
            // (leaving the separator blank line behind and eating a final `\n`).
            let drop = separator.unwrap_or(1);
            for _ in 0..drop {
                if out.ends_with('\n') {
                    out.pop();
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix(SEP_PREFIX) {
            separator = rest.trim().parse::<usize>().ok();
        }
    }
    if !found {
        // Nothing of ours in the file: hand it back untouched, newlines included.
        return text.to_string();
    }
    if !closed {
        // v3.0.6 (P2): the BEGIN marker was there but the END marker was not, so
        // everything after BEGIN was treated as "inside the block" and DELETED --
        // a truncated profile lost every line it had. An unterminated block is
        // not identifiable as ours, so the minimal repair is to drop only the
        // stray BEGIN line and keep the user's content.
        let mut kept = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            if line.trim_end() != MARKER_BEGIN {
                kept.push_str(line);
            }
        }
        return kept;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_is_bracketed_by_the_markers() {
        let block = block_for(1);
        assert!(block.starts_with(MARKER_BEGIN));
        assert!(block.trim_end().ends_with(MARKER_END));
        assert!(
            block.contains(&format!("{SEP_PREFIX}1")),
            "the separator count must be machine-readable: {block}"
        );
        assert!(SHIM.ends_with('\n'));
        assert!(!SHIM.contains('\r'));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_profile_is_written_through_not_replaced() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let real = dir.path().join("dotfiles-zprofile");
        let link = dir.path().join("profile");
        std::fs::write(&real, "export EDITOR=vim\n").expect("seed");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");

        ensure_block(&link).expect("install");

        assert!(
            std::fs::symlink_metadata(&link)
                .expect("stat")
                .file_type()
                .is_symlink(),
            "writing through a dotfile symlink must keep the link"
        );
        assert!(
            std::fs::read_to_string(&real)
                .expect("read target")
                .contains(MARKER_BEGIN),
            "the block must land in the link target"
        );
    }

    #[test]
    fn strip_block_ignores_a_foreign_marker() {
        let text = "# >>> close-other >>>\nexport OTHER=1\n# <<< close-other <<<\n";
        assert_eq!(strip_block(text), text);
    }

    /// v3.0.6 (P2): a BEGIN marker with no END marker used to swallow every
    /// following line, so uninstalling deleted the rest of the user's profile.
    #[test]
    fn an_unterminated_block_keeps_everything_after_it() {
        let text = "export A=1\n# >>> close >>>\nexport PATH=...\nexport USER_SETTING=2\nalias x=y\n";
        let out = strip_block(text);
        assert!(
            out.contains("export USER_SETTING=2"),
            "the user's lines after the stray marker must survive: {out:?}"
        );
        assert!(out.contains("alias x=y"), "{out:?}");
        assert!(
            !out.contains(MARKER_BEGIN),
            "only the stray BEGIN marker is removed: {out:?}"
        );
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-72: popping the separator newlines after the loop removed them from
    /// user lines appended after the block (and left the blank separator in the
    /// middle), so uninstall no longer restored the profile byte-for-byte.
    #[test]
    fn p2_72_uninstall_after_user_appends_restores_profile_exactly() {
        let dir = std::env::temp_dir().join(format!("close_p2c_launcher_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        let profile = dir.join(".zprofile");
        std::fs::write(&profile, "export X=1\n").unwrap();
        install_into(&bin, &profile).unwrap();
        let installed = std::fs::read_to_string(&profile).unwrap();
        assert!(installed.contains(MARKER_BEGIN));
        std::fs::write(&profile, format!("{installed}# after\necho hi\n")).unwrap();
        let report = uninstall_from(&bin, &profile).unwrap();
        assert_eq!(report.path_block, Change::Removed);
        assert_eq!(
            std::fs::read_to_string(&profile).unwrap(),
            "export X=1\n# after\necho hi\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P2-73: a profile merely CONTAINING the marker text (inside a string)
    /// was reported as Removed by uninstall and as already-installed by
    /// ensure_block, although strip_block matches whole lines only.
    #[test]
    fn p2_73_marker_substring_is_not_a_launcher_block() {
        let dir = std::env::temp_dir().join(format!("close_p2c_launcher_sub_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("bin");
        let profile = dir.join(".zprofile");
        let original = "echo \"mention # >>> close >>> in a string\"\n";
        std::fs::write(&profile, original).unwrap();
        let report = uninstall_from(&bin, &profile).unwrap();
        assert_eq!(report.path_block, Change::Absent, "a substring is not our block");
        assert_eq!(std::fs::read_to_string(&profile).unwrap(), original);

        let report = install_into(&bin, &profile).unwrap();
        assert_eq!(report.path_block, Change::Updated, "substring must not count as installed");
        let after = std::fs::read_to_string(&profile).unwrap();
        assert!(
            after.lines().any(|l| l.trim_end() == MARKER_BEGIN),
            "the real block must have been appended: {after}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P2-74: hand-built JSON broke on quotes/backslashes in the app path.
    #[test]
    fn p2_74_app_pointer_json_is_properly_escaped() {
        let _g = crate::test_support::lock_env();
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        let app = std::path::Path::new("/tmp/My \"Weird\" \\ App.app");
        let path = write_app_pointer(app).unwrap().expect("pointer written");
        let raw = std::fs::read_to_string(&path).unwrap();
        match prev {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        let v: serde_json::Value = serde_json::from_str(&raw).expect("launcher.json must be valid JSON");
        assert_eq!(v["app"], app.to_string_lossy().as_ref());
    }
}

/// v5.3.1 (B-11): Linux and the other unix targets install an exec shim that
/// points at the running binary, so a package-managed `close` works from a
/// plain shell without the desktop app.
#[cfg(unix)]
mod b11_exec_shim_tests {
    use super::*;

    fn fresh() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let bin = dir.path().join(".local").join("bin");
        let profile = dir.path().join(".profile");
        (dir, bin, profile)
    }

    #[test]
    fn exec_shim_is_created_executable_and_idempotent() {
        let (_d, bin, profile) = fresh();
        let first = install_exec_shim_into(&bin, &profile).expect("install");
        assert_eq!(first.shim, Change::Created, "first install creates the shim");

        let shim = std::fs::read_to_string(bin.join(SHIM_NAME)).expect("shim text");
        assert!(shim.starts_with("#!/bin/sh\n"), "shim must be a shell script: {shim:?}");
        assert!(shim.contains("exec '"), "shim must exec the quoted real binary: {shim:?}");
        let exe = std::env::current_exe().unwrap();
        assert!(
            shim.contains(&exe.to_string_lossy().as_ref()),
            "shim must point at the running binary {exe:?}: {shim:?}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(bin.join(SHIM_NAME)).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111, "shim must be executable");
        }

        let second = install_exec_shim_into(&bin, &profile).expect("reinstall");
        assert_eq!(second.shim, Change::Unchanged, "identical shim must not be rewritten");
    }

    #[test]
    fn exec_shim_block_lands_in_the_profile_exactly_once() {
        let (_d, bin, profile) = fresh();
        install_exec_shim_into(&bin, &profile).expect("install");
        install_exec_shim_into(&bin, &profile).expect("reinstall");
        let text = std::fs::read_to_string(&profile).expect("profile");
        assert_eq!(
            text.matches(MARKER_BEGIN).count(),
            1,
            "repeated installs must not duplicate the PATH block: {text:?}"
        );
        assert!(text.contains("$HOME/.local/bin"), "block must extend PATH: {text:?}");
    }

    #[test]
    fn exec_shim_reports_the_paths_it_installed() {
        let (_d, bin, profile) = fresh();
        let report = install_exec_shim_into(&bin, &profile).expect("install");
        assert_eq!(report.shim_path, bin.join(SHIM_NAME));
        assert_eq!(report.profile_path, profile);
    }
}

/// v5.3.1 (B-11 review P2): missing or relative home variables must yield None
/// so the installer keeps its explicit error instead of writing into the cwd.
mod b11_home_tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn missing_or_relative_home_is_none() {
        assert_eq!(home_dir_from(None, None), None);
        assert_eq!(home_dir_from(Some(OsString::from("")), None), None);
        assert_eq!(home_dir_from(Some(OsString::from("   ")), None), None);
        assert_eq!(home_dir_from(Some(OsString::from("relative/home")), None), None);
        assert_eq!(
            home_dir_from(Some(OsString::from("relative")), Some(OsString::from("../also-relative"))),
            None
        );
    }

    #[test]
    fn first_absolute_home_wins() {
        let abs = std::env::temp_dir();
        assert_eq!(home_dir_from(Some(abs.clone().into_os_string()), None), Some(abs.clone()));
        assert_eq!(
            home_dir_from(None, Some(abs.clone().into_os_string())),
            Some(abs.clone())
        );
        let other = abs.join("other-home");
        assert_eq!(
            home_dir_from(
                Some(abs.clone().into_os_string()),
                Some(other.into_os_string())
            ),
            Some(abs)
        );
    }
}
