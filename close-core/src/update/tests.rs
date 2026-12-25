use super::*;

fn plan(kind: PackageKind) -> InstallPlan {
    InstallPlan {
        kind,
        install_root: PathBuf::from("/opt/close-app"),
        staged: PathBuf::from("/tmp/close-stage/Close.app"),
        version: "3.0.6".into(),
        old_version: "3.0.5".into(),
        pid: 4242,
        log: PathBuf::from("/tmp/close-update.log"),
        boot_marker: PathBuf::from("/tmp/close-boot"),
        failed_marker: PathBuf::from("/tmp/close-failed"),
        boot_timeout: 60,
    }
}

/// v3.0.6 (P2): `fail_update` used to `rm -rf` the install directory FIRST
/// and unconditionally. When the failure came before the swap (read-only
/// parent, "cannot move the old install aside"), that directory was still
/// the WORKING old build -- and the backup did not exist, so nothing was
/// restored: the update deleted the app it was trying to upgrade.
#[test]
fn a_failure_before_the_swap_does_not_delete_the_old_install() {
    let script = script_sh(&plan(PackageKind::AppBundleZip));
    let body = script
        .split("fail_update() {")
        .nth(1)
        .expect("the script must define fail_update");
    let cleanup = body
        .find("rm -rf")
        .expect("the cleanup is still there for the post-swap case");
    let guard = body
        .find("if [ -e \"$BACKUP\" ]")
        .expect("the cleanup must be guarded by \"the old install was moved aside\"");
    assert!(
        guard < cleanup,
        "the guard has to come BEFORE the removal:\n{body}"
    );
    assert!(
        body.contains("nothing to undo"),
        "the no-backup branch must say so:\n{body}"
    );
}

/// The AppImage path removes a FILE, not a tree; the guard applies to both.
#[test]
fn the_appimage_cleanup_is_guarded_too() {
    let script = script_sh(&plan(PackageKind::AppImage));
    let body = script.split("fail_update() {").nth(1).expect("fail_update");
    assert!(body.contains("if [ -e \"$BACKUP\" ]"), "{body}");
    assert!(body.contains("rm -f"), "an AppImage is a file: {body}");
}
