//! v3.0 R8-H4 (1 and 2): a write may not escape the workspace through a
//! symlink, and a page fetch may not leave HTTP.
//!
//! Localhost is the case these tests protect from an over-eager fix: verifying
//! a locally served page is a product feature, so it must keep working.

use close_core::net::check_fetch_url;
use close_core::tools::write_file::WriteFileTool;
use close_core::tool::Tool;

/// A symlink inside the workspace pointing outside it must be refused.
#[cfg(unix)]
#[test]
fn a_symlink_that_escapes_the_workspace_is_refused() {
    let root = std::env::temp_dir().join(format!("close_r8_symlink_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let outside = root.join("outside");
    let inside = root.join("inside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&inside).unwrap();
    let secret = outside.join("secret.txt");
    std::fs::write(&secret, "do not touch").unwrap();
    // inside/link.txt -> outside/secret.txt
    let link = inside.join("link.txt");
    std::os::unix::fs::symlink(&secret, &link).unwrap();

    // The tool treats the process cwd as the workspace, exactly as the GUI does
    // (it is launched in the project folder).
    let previous = std::env::current_dir().unwrap();
    std::env::set_current_dir(&inside).unwrap();
    let tool = WriteFileTool;
    let result = tool.run(serde_json::json!({
        "path": link.to_string_lossy(),
        "content": "overwritten"
    }));
    assert!(
        result.is_err(),
        "writing through a symlink that leaves the workspace must fail, got {result:?}"
    );
    std::env::set_current_dir(&previous).unwrap();
    assert_eq!(
        std::fs::read_to_string(&secret).unwrap(),
        "do not touch",
        "the file outside the workspace is unchanged"
    );
}

#[test]
fn a_page_fetch_may_not_leave_http_and_may_not_touch_cloud_metadata() {
    for refused in [
        "file:///etc/passwd",
        "gopher://example.com/1",
        "ftp://example.com/x",
        "data:text/html,hi",
        "http://169.254.169.254/latest/meta-data/",
        "http://[169.254.169.254]/latest/meta-data/",
        "http://metadata.google.internal/computeMetadata/v1/",
    ] {
        assert!(
            check_fetch_url(refused).is_err(),
            "{refused} must be refused"
        );
    }
    // The local-page feature must survive: these are the URLs the CRAFT loop
    // and the workspace preview actually use.
    for allowed in [
        "http://127.0.0.1:8787/",
        "http://localhost:3000/index.html",
        "https://example.com/docs",
        "http://[::1]:8080/app",
    ] {
        assert!(
            check_fetch_url(allowed).is_ok(),
            "{allowed} must stay allowed (local verification is a feature)"
        );
    }
}
