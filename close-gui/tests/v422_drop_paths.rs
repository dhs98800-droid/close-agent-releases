//! v4.2.2 regression tests: unified file drag-and-drop import.
//!
//! Windows failed because the desktop shell only listened to HTML5 drop events
//! (suppressed by Tauri on WebView2). The fix feeds native dropped paths to
//! `close_gui::drop_import::import_dropped_paths`; these tests exercise the
//! real filesystem path (files, folders, Unicode names, missing paths, limits).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use close_gui::drop_import::{
    display_name_cross_platform, import_dropped_paths, is_windows_absolute_path,
    normalize_dropped_path, MAX_DROPPED_FILES,
};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn isolate(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "close-v422-drop-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::create_dir_all(root.join("work")).unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", root.join("data"));
    root
}

fn write(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn a_single_dropped_file_is_stored_as_an_attachment() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = isolate("single");
    let src = root.join("work").join("note.md");
    let body = b"# dropped\nhello\n";
    write(&src, body);
    let res = import_dropped_paths(&[src.to_string_lossy().to_string()], None);
    assert!(res.errors.is_empty(), "unexpected errors: {:?}", res.errors);
    assert_eq!(res.files.len(), 1);
    let f = &res.files[0];
    assert_eq!(f.name, "note.md");
    assert_eq!(f.size, body.len() as u64);
    assert_eq!(f.mime, "text/plain");
    let stored = PathBuf::from(&f.path);
    assert!(stored.is_file(), "stored attachment must exist: {stored:?}");
    assert_eq!(std::fs::read(&stored).unwrap(), body);
    let attachments = close_core::paths::attachments_dir();
    assert!(
        stored.starts_with(&attachments),
        "attachment must live under the attachments dir: {stored:?}"
    );
}

#[test]
fn windows_paths_and_unicode_names_keep_their_basename_and_mime() {
    assert_eq!(
        display_name_cross_platform("C:\\Users\\\u{6f8d}\u{9ece}\\Desktop\\\u{62a5}\u{544a} 2026.pdf"),
        "\u{62a5}\u{544a} 2026.pdf"
    );
    assert_eq!(display_name_cross_platform("\\\\server\\share\\\u{56fe}\u{7247}.png"), "\u{56fe}\u{7247}.png");
    assert!(is_windows_absolute_path(r"C:\a.txt"));
    assert!(is_windows_absolute_path(r"\\?\C:\a.txt"));
    assert!(!is_windows_absolute_path("/tmp/a.txt"));
    assert_eq!(
        normalize_dropped_path(r#""C:\a b\c.txt""#).as_deref(),
        Some(r"C:\a b\c.txt")
    );

    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = isolate("unicode");
    let src = root.join("work").join("\u{62a5}\u{544a} 2026.txt");
    write(&src, "\u{4e2d}\u{6587}\u{5185}\u{5bb9}".as_bytes());
    let res = import_dropped_paths(&[src.to_string_lossy().to_string()], None);
    assert!(res.errors.is_empty(), "unexpected errors: {:?}", res.errors);
    assert_eq!(res.files.len(), 1);
    assert_eq!(res.files[0].name, "\u{62a5}\u{544a} 2026.txt");
    assert_eq!(res.files[0].mime, "text/plain");
    assert!(Path::new(&res.files[0].path).is_file());
}

#[test]
fn multiple_dropped_files_import_in_one_call() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = isolate("multi");
    let a = root.join("work").join("a.txt");
    let b = root.join("work").join("b.png");
    write(&a, b"alpha");
    write(&b, b"\x89PNG\r\n\x1a\nrest");
    let res = import_dropped_paths(
        &[
            a.to_string_lossy().to_string(),
            b.to_string_lossy().to_string(),
        ],
        Some("sess-1"),
    );
    assert!(res.errors.is_empty(), "unexpected errors: {:?}", res.errors);
    let names: Vec<&str> = res.files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["a.txt", "b.png"]);
    assert_eq!(res.files[1].mime, "image/png");
    for f in &res.files {
        assert!(Path::new(&f.path).starts_with(
            close_core::paths::attachments_dir().join("sess-1")
        ));
    }
}

#[test]
fn dropping_a_folder_expands_nested_files_deterministically() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = isolate("folder");
    let dir = root.join("work").join("\u{9879}\u{76ee}");
    write(&dir.join("top.md"), b"top");
    write(&dir.join("sub").join("\u{62a5}\u{544a}.txt"), b"nested");
    write(&dir.join("sub").join("deep").join("data.json"), b"{\"a\":1}");
    write(&dir.join("empty.txt"), b"");
    let res = import_dropped_paths(&[dir.to_string_lossy().to_string()], None);
    let names: Vec<&str> = res.files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["data.json", "\u{62a5}\u{544a}.txt", "top.md"]);
    assert!(
        res.errors.iter().any(|e| e.contains("empty.txt") && e.contains("0 bytes")),
        "empty nested file must be reported, got: {:?}",
        res.errors
    );
}

#[test]
fn missing_paths_report_errors_while_good_files_still_import() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = isolate("mixed");
    let good = root.join("work").join("ok.txt");
    write(&good, b"ok");
    let missing = root.join("work").join("nope.txt");
    let good_s = good.to_string_lossy().to_string();
    let res = import_dropped_paths(
        &[
            missing.to_string_lossy().to_string(),
            good_s.clone(),
            good_s.clone(), // duplicate input must not attach twice
            String::new(),
        ],
        None,
    );
    assert_eq!(res.files.len(), 1, "only the good file attaches: {:?}", res.files);
    assert_eq!(res.files[0].name, "ok.txt");
    assert!(
        res.errors.iter().any(|e| e.contains("nope.txt") && e.contains("cannot read")),
        "missing path must be named: {:?}",
        res.errors
    );
    assert!(
        res.errors.iter().any(|e| e.contains("empty or invalid path")),
        "empty path must be reported: {:?}",
        res.errors
    );
}

#[test]
fn empty_drop_input_and_session_traversal_are_handled() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let empty = import_dropped_paths(&[], None);
    assert!(empty.files.is_empty());
    assert_eq!(empty.errors, vec!["no dropped paths".to_string()]);

    let root = isolate("traversal");
    let src = root.join("work").join("x.txt");
    write(&src, b"x");
    let res = import_dropped_paths(&[src.to_string_lossy().to_string()], Some("../../escape"));
    assert!(res.errors.is_empty(), "unexpected errors: {:?}", res.errors);
    let stored = PathBuf::from(&res.files[0].path);
    let attachments = close_core::paths::attachments_dir();
    assert!(
        stored.starts_with(&attachments),
        "session id must never escape attachments dir: {stored:?}"
    );
    let rel = stored.strip_prefix(&attachments).unwrap();
    assert_eq!(rel.components().count(), 2, "expected <session>/<file>, got {rel:?}");
}

#[test]
fn folder_expansion_is_capped_with_a_clear_error() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = isolate("cap");
    let dir = root.join("work").join("many");
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..(MAX_DROPPED_FILES + 3) {
        write(&dir.join(format!("f{i:03}.txt")), b"x");
    }
    let res = import_dropped_paths(&[dir.to_string_lossy().to_string()], None);
    assert_eq!(res.files.len(), MAX_DROPPED_FILES);
    assert!(
        res.errors.iter().any(|e| e.contains("at most")),
        "must explain the cap: {:?}",
        res.errors
    );
}
