use super::*;

/// A throw-away undo directory + a workspace OUTSIDE it.
///
/// No environment variable is touched: `pre_image_at` / `load_manifest_in`
/// take the directory explicitly, so these tests cannot race the rest of the
/// suite (mutating `CLOSE_CODE_DATA_DIR` from a test made unrelated journal
/// tests flaky under parallel execution).
struct Scope {
    root: PathBuf,
    data: PathBuf,
    work: PathBuf,
}

impl Scope {
    fn new(tag: &str) -> Self {
        let stamp = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(format!("close-preimage-{tag}-{stamp}"));
        let data = root.join("data");
        let work = root.join("work");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        Self { root, data, work }
    }
    fn dir(&self) -> &Path {
        &self.data
    }
    fn work(&self) -> PathBuf {
        self.work.clone()
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn pre_image_backs_up_existing_bytes_before_the_write() {
    let _g = crate::test_support::lock_env();
    let scope = Scope::new("existing");
    let file = scope.work().join("a.txt");
    std::fs::write(&file, b"ORIGINAL").unwrap();

    let pre = pre_image_at("task-1", std::slice::from_ref(&file), scope.dir());

    assert!(pre.is_clean(), "existing small file must be protected");
    assert_eq!(pre.backups.len(), 1);
    let backup = &pre.backups[0].1;
    assert_eq!(
        std::fs::read(backup).unwrap(),
        b"ORIGINAL",
        "the pre-image must hold the ORIGINAL bytes"
    );

    // The caller writes only now.
    std::fs::write(&file, b"CHANGED").unwrap();

    let m = load_manifest_in(scope.dir()).unwrap();
    let change = m
        .changes
        .iter()
        .find(|c| c.path == file)
        .expect("manifest must record the change");
    assert_eq!(change.backup_status, "backed_up");
    std::fs::copy(change.backup_path.as_ref().unwrap(), &file).unwrap();
    assert_eq!(
        std::fs::read(&file).unwrap(),
        b"ORIGINAL",
        "undo must restore the original bytes"
    );
}

#[test]
fn pre_image_records_a_new_file_as_created() {
    let _g = crate::test_support::lock_env();
    let scope = Scope::new("created");
    let file = scope.work().join("brand-new.txt");

    let pre = pre_image_at("task-2", std::slice::from_ref(&file), scope.dir());

    assert_eq!(pre.created, vec![file.clone()]);
    assert!(pre.backups.is_empty());
    let m = load_manifest_in(scope.dir()).unwrap();
    let c = m.changes.iter().find(|c| c.path == file).unwrap();
    assert_eq!(c.kind, "created");
    assert_eq!(c.backup_status, "new_file");
}

#[test]
fn pre_image_reports_too_large_instead_of_pretending() {
    let scope = Scope::new("toolarge");
    let file = scope.work().join("big.txt");
    std::fs::write(&file, b"0123456789").unwrap();

    // Simulate an already-huge file by lowering the effective cap via the
    // pure function's input: a file larger than the cap is detected by
    // metadata, so make the file exceed a tiny cap by env override ONLY
    // inside this test, then restore it immediately.
    let _g = crate::test_support::lock_env();
    std::env::set_var("CLOSE_UNDO_MAX_FILE_BYTES", "4");
    let pre = pre_image_at("task-3", std::slice::from_ref(&file), scope.dir());
    std::env::remove_var("CLOSE_UNDO_MAX_FILE_BYTES");

    assert!(!pre.is_clean(), "an oversized file must NOT report clean");
    assert!(pre.backups.is_empty());
    let (path, reason) = &pre.unprotected[0];
    assert_eq!(path, &file);
    assert!(reason.starts_with("too_large"), "got {reason}");
    assert!(pre.warning().unwrap().contains("not undoable"));
}

#[test]
fn pre_image_without_a_task_scope_never_claims_recoverability() {
    let _g = crate::test_support::lock_env();
    let scope = Scope::new("noscope");
    let file = scope.work().join("a.txt");
    std::fs::write(&file, b"x").unwrap();

    // Empty task id: a bare tool invocation with no agent scope.
    let pre = pre_image_at("", std::slice::from_ref(&file), scope.dir());

    assert!(pre.backups.is_empty());
    assert_eq!(pre.unprotected[0].1, "no_task_scope");
    assert!(pre.warning().is_some());
}

#[test]
fn repeated_pre_image_keeps_the_first_pre_image() {
    let scope = Scope::new("firstwins");
    let file = scope.work().join("a.txt");
    std::fs::write(&file, b"v1").unwrap();

    let first = pre_image_at("task-4", std::slice::from_ref(&file), scope.dir());
    std::fs::write(&file, b"v2").unwrap();
    let second = pre_image_at("task-4", std::slice::from_ref(&file), scope.dir());

    assert_eq!(std::fs::read(&first.backups[0].1).unwrap(), b"v1");
    assert_eq!(
        std::fs::read(&second.backups[0].1).unwrap(),
        b"v1",
        "a later backup must never overwrite the original pre-image"
    );
    assert_eq!(
        first.backups[0].1, second.backups[0].1,
        "the same backup path is reused"
    );
}

#[test]
fn pre_image_skips_excluded_binary_extensions_with_a_reason() {
    let _g = crate::test_support::lock_env();
    let scope = Scope::new("excluded");
    let file = scope.work().join("payload.bin");
    std::fs::write(&file, b"\x7fELF").unwrap();

    let pre = pre_image_at("task-5", std::slice::from_ref(&file), scope.dir());

    assert!(!pre.is_clean());
    assert_eq!(pre.unprotected[0].1, "excluded");
    assert!(pre.warning().unwrap().contains("not undoable"));
}

#[test]
fn pre_image_is_idempotent_for_repeated_targets_in_one_call() {
    let _g = crate::test_support::lock_env();
    let scope = Scope::new("dupes");
    let file = scope.work().join("a.txt");
    std::fs::write(&file, b"x").unwrap();

    let pre = pre_image_at("task-6", &[file.clone(), file.clone(), file], scope.dir());

    assert_eq!(pre.backups.len(), 1, "one pre-image per distinct path");
}
