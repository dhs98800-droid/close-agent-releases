//! v3.1 P1 (D4): a failed LSP spawn is retried after the cooldown instead of
//! staying disabled for the rest of the process.

use std::time::Duration;

#[cfg(unix)]
#[test]
fn a_failed_spawn_is_retried_after_the_cooldown() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("close-lsp-retry-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let marker = dir.join("failed-once");
    let mock = env!("CARGO_BIN_EXE_close-lsp-mock");
    let script = dir.join("flaky-lsp.sh");
    let body = format!(
        "#!/bin/sh\nif [ ! -f '{}' ]; then : > '{}'; exit 1; fi\nexec '{}'\n",
        marker.display(),
        marker.display(),
        mock
    );
    std::fs::write(&script, body).expect("write script");
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    std::env::set_var("CLOSE_LSP_CMD", &script);
    std::env::set_var("CLOSE_LSP_ROOT", &dir);

    let first = close_lsp::find_symbol("calculate_total");
    assert!(first.is_none(), "the first spawn fails (script exits before answering)");
    let second = close_lsp::find_symbol("calculate_total");
    assert!(second.is_none(), "within the cooldown the client must not respawn");

    std::thread::sleep(Duration::from_millis(2300));
    let third = close_lsp::find_symbol("calculate_total")
        .expect("after the cooldown the next call must retry and connect");
    assert_eq!(third.len(), 1);
    assert_eq!(third[0].line, 3);

    std::env::remove_var("CLOSE_LSP_CMD");
    std::env::remove_var("CLOSE_LSP_ROOT");
    let _ = std::fs::remove_dir_all(&dir);
}
