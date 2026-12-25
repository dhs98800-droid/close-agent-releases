//! v1.1.10 launcher contract (`docs/CLI-LAUNCH-PLAN.md` §6/§7).
//!
//! The installer touches two files outside the app — `bin/close` and the shell
//! profile — so the rules that matter are: idempotent, additive, reversible.
//! Every case here runs against a temp directory; the real `$HOME` is never
//! used and no test runs the installer for real.

use close_core::launcher::{self, Change};

fn temp() -> tempfile::TempDir {
    tempfile::tempdir().expect("temp dir")
}

#[test]
fn install_creates_an_executable_shim_and_one_bracketed_block() {
    let dir = temp();
    let bin = dir.path().join("bin");
    let profile = dir.path().join("profile");
    std::fs::write(&profile, "export EDITOR=vim\n").expect("seed profile");

    let report = launcher::install_into(&bin, &profile).expect("install");

    assert_eq!(report.shim, Change::Created);
    assert_eq!(report.path_block, Change::Updated);

    let shim = bin.join("close");
    assert_eq!(
        std::fs::read_to_string(&shim).expect("read shim"),
        launcher::SHIM,
        "the installed launcher must be the repository file, byte for byte"
    );
    // The executable bit only exists as a POSIX concept. Windows needs no
    // equivalent: the shim is a `sh` script and the installer is a no-op there,
    // so asserting a mode would be asserting the OS.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&shim).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o755, "the shim must be executable");
    }

    let text = std::fs::read_to_string(&profile).expect("read profile");
    assert!(
        text.starts_with("export EDITOR=vim\n"),
        "existing profile lines must survive untouched: {text}"
    );
    assert_eq!(
        text.matches(launcher::MARKER_BEGIN).count(),
        1,
        "exactly one block: {text}"
    );
    assert_eq!(text.matches(launcher::MARKER_END).count(), 1, "{text}");
}

#[test]
fn a_second_install_changes_nothing() {
    let dir = temp();
    let bin = dir.path().join("bin");
    let profile = dir.path().join("profile");

    launcher::install_into(&bin, &profile).expect("first install");
    let after_first = std::fs::read_to_string(&profile).expect("read");

    let report = launcher::install_into(&bin, &profile).expect("second install");
    assert_eq!(report.shim, Change::Unchanged, "the shim must not be rewritten");
    assert_eq!(
        report.path_block,
        Change::Unchanged,
        "the profile must not gain a second block"
    );
    assert_eq!(
        std::fs::read_to_string(&profile).expect("read"),
        after_first,
        "an idempotent install must leave the profile byte-identical"
    );
}

#[test]
fn a_modified_shim_is_replaced_on_upgrade() {
    let dir = temp();
    let bin = dir.path().join("bin");
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&bin).expect("bin dir");
    std::fs::write(bin.join("close"), "#!/bin/sh\nexit 0\n").expect("stale shim");

    let report = launcher::install_into(&bin, &profile).expect("install");
    assert_eq!(
        report.shim,
        Change::Updated,
        "an old launcher must be replaced, not left behind"
    );
    assert_eq!(
        std::fs::read_to_string(bin.join("close")).expect("read"),
        launcher::SHIM
    );
}

#[test]
fn uninstall_restores_the_profile_byte_for_byte() {
    let dir = temp();
    let bin = dir.path().join("bin");
    let profile = dir.path().join("profile");
    let original = "export EDITOR=vim\nexport PATH=\"$HOME/opt/bin:$PATH\"\n";
    std::fs::write(&profile, original).expect("seed");

    launcher::install_into(&bin, &profile).expect("install");
    let report = launcher::uninstall_from(&bin, &profile).expect("uninstall");

    assert_eq!(report.shim, Change::Removed);
    assert_eq!(report.path_block, Change::Removed);
    assert!(!bin.join("close").exists(), "the shim must be gone");
    assert_eq!(
        std::fs::read_to_string(&profile).expect("read"),
        original,
        "uninstall must leave the profile exactly as it was"
    );
}

#[test]
fn uninstall_of_something_never_installed_is_not_an_error() {
    let dir = temp();
    let bin = dir.path().join("bin");
    let profile = dir.path().join("profile");

    let report = launcher::uninstall_from(&bin, &profile).expect("uninstall");
    assert_eq!(report.shim, Change::Absent);
    assert_eq!(report.path_block, Change::Absent);
}

#[test]
fn a_foreign_marker_block_is_left_alone() {
    let dir = temp();
    let bin = dir.path().join("bin");
    let profile = dir.path().join("profile");
    let foreign = "# >>> close-other >>>\nexport OTHER=1\n# <<< close-other <<<\n";
    std::fs::write(&profile, foreign).expect("seed");

    launcher::install_into(&bin, &profile).expect("install");
    let text = std::fs::read_to_string(&profile).expect("read");
    assert!(
        text.starts_with(foreign),
        "someone else's block must not be touched: {text}"
    );

    launcher::uninstall_from(&bin, &profile).expect("uninstall");
    assert_eq!(
        std::fs::read_to_string(&profile).expect("read"),
        foreign,
        "uninstall must remove only our own block"
    );
}

#[test]
fn the_bundle_is_found_from_the_shell_executable() {
    let exe = std::path::Path::new("/Applications/Close Agent.app/Contents/MacOS/close-app");
    assert_eq!(
        launcher::app_bundle_from_exe(exe),
        Some(std::path::PathBuf::from("/Applications/Close Agent.app"))
    );

    let dev = std::path::Path::new("/tmp/target/release/close-app");
    assert_eq!(
        launcher::app_bundle_from_exe(dev),
        None,
        "a dev binary is not inside a bundle"
    );
}

/// Six profile shapes, one per realistic editor of `.zprofile`. Install puts the
/// block in; uninstall must hand the file back byte for byte — including the
/// cases where the user's file ends without a newline, or with more than one.
/// The separator the installer adds has to be recorded so it can be taken away
/// again, rather than guessed at with a `ends_with("\n\n")` loop.
#[test]
fn uninstall_restores_every_profile_shape_byte_for_byte() {
    let shapes: [(&str, &str); 6] = [
        ("no trailing newline", "export EDITOR=vim"),
        ("one trailing newline", "export EDITOR=vim\n"),
        ("two trailing newlines", "export EDITOR=vim\n\n"),
        ("three trailing newlines", "export EDITOR=vim\n\n\n"),
        ("blank line in the middle", "export EDITOR=vim\n\nexport PAGER=less\n"),
        ("empty file", ""),
    ];
    for (name, original) in shapes {
        let dir = temp();
        let bin = dir.path().join("bin");
        let profile = dir.path().join("profile");
        std::fs::write(&profile, original).expect("seed");

        launcher::install_into(&bin, &profile).expect("install");
        let installed = std::fs::read_to_string(&profile).expect("read");
        assert!(
            installed.len() > original.len(),
            "{name}: the block must actually be installed"
        );

        launcher::uninstall_from(&bin, &profile).expect("uninstall");
        assert_eq!(
            std::fs::read_to_string(&profile).expect("read"),
            original,
            "{name}: uninstall must restore the profile byte for byte"
        );
    }
}
