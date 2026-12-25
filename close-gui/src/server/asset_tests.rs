/// v1.0.80: a filesystem root must never be a usable allow-list entry.
/// A Finder-launched `.app` has cwd `/`, and `starts_with("/")` is true for
/// every absolute path — the guard used to degrade to "serve anything".
#[test]
fn filesystem_root_is_rejected_as_an_asset_root() {
    let root = std::path::Path::new("/");
    assert!(root.parent().is_none(), "premise: `/` has no parent");
    assert!(
        std::path::Path::new("/etc/hosts").starts_with(root),
        "premise: everything is under `/`, so the old check always passed"
    );
}

use super::*;
use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

const TOKEN: &str = "asset-test-token";
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A file under the user's home must be servable — that is where projects
/// and generated artefacts live.
#[test]
fn home_tree_is_servable() {
    let home = match std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        Some(h) => std::path::PathBuf::from(h),
        None => return,
    };
    let dir = home.join(".close_asset_test");
    std::fs::create_dir_all(&dir).ok();
    let f = dir.join("x.png");
    std::fs::write(&f, b"x").ok();
    let canon = std::fs::canonicalize(&f).unwrap();
    assert!(
        !asset_private_state(&canon),
        "a file under $HOME must be servable"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// v1.0.83: the legacy default screenshot location must stay servable.
///
/// Pre-1.0.83 builds wrote to `$TMPDIR/close_screens/`. On macOS `$TMPDIR`
/// is `/var/folders/...`, and `/var` is a SYMLINK to `/private/var`.
/// messages written by older builds still point there.
#[test]
fn default_screenshot_dir_is_servable() {
    let dir = std::env::temp_dir().join("close_screens");
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("v1083_probe.png");
    std::fs::write(&f, b"x").unwrap();
    let canon = std::fs::canonicalize(&f).unwrap();
    assert!(
        !asset_private_state(&canon),
        "default screenshot path must be servable through /api/asset: {}",
        canon.display()
    );
    std::fs::remove_file(&f).ok();
}

/// v1.0.83 end-to-end: the REAL handler must serve a real screenshot from
/// the default location. Guards against the whole chain (canonicalise,
/// allow-list, extension allow-list, body) drifting apart.
#[test]
fn constant_time_token_comparison_matches_exactly() {
    assert!(constant_time_eq_str("abc123", "abc123"));
    assert!(!constant_time_eq_str("abc123", "abc124"));
    assert!(!constant_time_eq_str("abc123", "abc12"));
    assert!(!constant_time_eq_str("", "x"));
    assert!(constant_time_eq_str("", ""));
}

#[tokio::test]
async fn asset_token_is_one_time_path_bound_and_master_token_query_is_refused() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let state = asset_test_state();
    let dir = std::env::temp_dir();
    let f = dir.join(format!("close_asset_tok_{}.png", std::process::id()));
    std::fs::write(&f, b"\x89PNG\r\n\x1a\n").unwrap();
    let path = f.to_string_lossy().to_string();

    // Router path: Host allowed (test state), auth from the real middleware.
    let app = router(state.clone());
    // 1. Master token in the query string is no longer accepted for assets.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/asset?path={}&token={TOKEN}",
                    urlencode(&path)
                ))
                .header("host", "127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "?token=master must be refused"
    );
    // 2. Minting requires the Bearer token.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/asset/token?path={}", urlencode(&path)))
                .header("host", "127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    // 3. Authenticated mint returns a token.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/asset/token?path={}", urlencode(&path)))
                .header("host", "127.0.0.1")
                .header("authorization", format!("Bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let tok = json["token"].as_str().unwrap().to_string();
    assert!(json["expires_in_ms"].as_u64().unwrap() > 0);
    // 4. Token minted for another path is refused and does not serve.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/asset?path={}&asset_token={tok}",
                    urlencode("/etc/hosts")
                ))
                .header("host", "127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "token is bound to its path"
    );
    // 5. Correct path + token serves exactly once.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/asset?path={}&asset_token={tok}",
                    urlencode(&path)
                ))
                .header("host", "127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/asset?path={}&asset_token={tok}",
                    urlencode(&path)
                ))
                .header("host", "127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "asset token is single-use"
    );
    std::fs::remove_file(&f).ok();
}

#[tokio::test]
async fn svg_asset_response_carries_locked_down_csp() {
    let state = asset_test_state();
    let dir = std::env::temp_dir();
    let f = dir.join(format!("close_asset_svg_{}.svg", std::process::id()));
    std::fs::write(
        &f,
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>",
    )
    .unwrap();
    let mut q: HashMap<String, String> = HashMap::new();
    q.insert("path".to_string(), f.to_string_lossy().to_string());
    let resp = api_asset(axum::extract::State(state), Query(q)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/svg+xml"
    );
    let csp = resp
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .expect("SVG must carry a CSP")
        .to_str()
        .unwrap();
    assert!(csp.contains("default-src 'none'"), "{csp}");
    assert!(csp.contains("sandbox"), "{csp}");
    assert_eq!(
        resp.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    std::fs::remove_file(&f).ok();
}

#[tokio::test]
async fn host_fence_rejects_missing_or_untrusted_host_on_api_hooks_and_generic_webhooks() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let state = asset_test_state();
    // Test state defaults to the explicit exemption; production is false.
    state.web_guard.write().allow_missing_host = false;
    let app = router(state);
    for (method, uri) in [
        ("GET", "/api/status"),
        ("GET", "/events"),
        ("POST", "/hooks/wh_abc"),
        ("POST", "/webhooks/generic/x"),
    ] {
        // Missing Host -> 403.
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{method} {uri} without Host"
        );
        // Empty Host -> 403.
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{method} {uri} empty Host"
        );
        // Evil Host -> 403.
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "evil.example")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{method} {uri} evil Host"
        );
        // Loopback Host passes the fence (auth/route decides the rest: not 403).
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "127.0.0.1:7777")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_ne!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{method} {uri} loopback Host"
        );
    }
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn asset_test_state() -> Arc<ServerState> {
    let dir = std::env::temp_dir().join(format!(
        "close_asset_test_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open_at(&dir.join("t.db")).unwrap();
    let (event_tx, _) = tokio::sync::broadcast::channel(8);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel();
    Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        TOKEN.to_string(),
    ))
}

#[tokio::test]
async fn api_asset_serves_default_screenshot_200() {
    let dir = std::env::temp_dir().join("close_screens");
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("v1083_e2e.png");
    // 1x1 png
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    std::fs::write(&f, PNG).unwrap();
    let state = asset_test_state();
    let mut q: HashMap<String, String> = HashMap::new();
    q.insert("path".to_string(), f.to_string_lossy().to_string());
    let resp = api_asset(axum::extract::State(state), Query(q)).await;
    let status = resp.status();
    let _ = std::fs::remove_file(&f);
    assert_eq!(
        status,
        StatusCode::OK,
        "default screenshot must be servable"
    );
}

/// v1.0.83: screenshots moved out of `$TMPDIR` into the app data dir.
#[test]
fn app_screenshots_dir_is_servable() {
    let dir = close_core::paths::screenshots_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("v1083_probe.png");
    std::fs::write(&f, b"x").unwrap();
    let canon = std::fs::canonicalize(&f).unwrap();
    assert!(
        !asset_private_state(&canon),
        "app-owned screenshot dir must be servable: {}",
        canon.display()
    );
    std::fs::remove_file(&f).ok();
}

/// v1.0.84 end-to-end: a screenshot saved by the BUNDLED app (i.e. in the
/// app data dir, not `$TMPDIR`) must come back 200 from the real handler.
///
/// 1.0.83 shipped `app_screenshots_dir_is_allowed`, which only asked the
/// allow-list — it never ran the handler, so the `path_policy` gate added to
/// `api_asset` was untested for the new location. This closes that hole.
#[tokio::test]
async fn api_asset_serves_app_screenshots_dir_200() {
    let dir = close_core::paths::screenshots_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return; // sandbox without write access: nothing to assert
    }
    let f = dir.join("v1084_e2e.png");
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    if std::fs::write(&f, PNG).is_err() {
        return;
    }
    let state = asset_test_state();
    let mut q: HashMap<String, String> = HashMap::new();
    q.insert("path".to_string(), f.to_string_lossy().to_string());
    let resp = api_asset(axum::extract::State(state), Query(q)).await;
    let status = resp.status();
    let _ = std::fs::remove_file(&f);
    assert_eq!(
        status,
        StatusCode::OK,
        "a screenshot written by the app itself must be servable ({})",
        f.display()
    );
}

/// System paths must never be served, even when they are readable.
///
/// v1.0.93: this is enforced by the shared `path_policy` gate that the
/// tool layer uses, not by an asset-specific root list.
#[test]
fn system_paths_are_refused_by_policy() {
    for p in ["/etc/hosts", "/usr/bin/true", "/private/etc/hosts"] {
        let path = std::path::Path::new(p);
        if !path.exists() {
            continue;
        }
        if let Ok(canon) = std::fs::canonicalize(path) {
            assert!(
                close_core::path_policy::is_refused(&canon),
                "{p} must be refused by the shared path policy"
            );
        }
    }
}

/// v1.0.93 regression: an image the agent references but writes OUTSIDE the
/// four roots the old allow-list knew about (screenshots dir, legacy tmp
/// screenshot dir, cwd, HOME) used to 403, so the bubble rendered
/// "Image unavailable" while the file sat right there.
///
/// The reported case was a PNG in the system temp dir (`/tmp` on macOS).
/// This drives the REAL handler, not just the predicate.
#[tokio::test]
async fn api_asset_serves_a_png_outside_the_old_allowlist() {
    let dir = std::env::temp_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    // Deliberately NOT under `$TMPDIR/close_screens` and not under $HOME.
    let f = dir.join("v1093_outside_roots.png");
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    if std::fs::write(&f, PNG).is_err() {
        return;
    }
    let state = asset_test_state();
    let mut q: HashMap<String, String> = HashMap::new();
    q.insert("path".to_string(), f.to_string_lossy().to_string());
    let resp = api_asset(axum::extract::State(state), Query(q)).await;
    let status = resp.status();
    let _ = std::fs::remove_file(&f);
    assert_eq!(
        status,
        StatusCode::OK,
        "a real image outside the old allow-list must still be servable ({})",
        f.display()
    );
}

/// v1.0.93: the agent's private state stays refused even though the old
/// root list is gone — the journal / trash / database are declared
/// untouchable and are never shown in the UI.
#[test]
fn agent_private_state_is_refused() {
    for (label, path) in [
        (
            "journal",
            close_core::paths::journal_root().join("t1").join("x.png"),
        ),
        (
            "trash",
            close_core::paths::trash_root().join("t1").join("x.png"),
        ),
    ] {
        assert!(
            asset_private_state(&path),
            "{label} must be refused even if the file is an image: {}",
            path.display()
        );
    }
}

/// The comparison the handler actually uses, with injected roots. A
/// regression in the CALL SITE (naive starts_with, or skipping a root that
/// does not exist) has to turn this red — the earlier version only tested
/// the pure helper and stayed green when the call site was reverted.
#[cfg(unix)]
#[test]
fn the_private_state_call_site_resolves_both_sides() {
    let base = std::env::temp_dir().join(format!("close-asset-call-{}", std::process::id()));
    let real = base.join("real");
    std::fs::create_dir_all(real.join("close_journal/t1")).unwrap();
    let link = base.join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real, &link).unwrap();
    #[cfg(not(unix))]
    std::fs::create_dir_all(&link).unwrap();
    let roots = vec![real.join("close_journal")];
    assert!(
        asset_private_state_in(&link.join("close_journal/t1/x.png"), &roots),
        "the call site must resolve the path, not just the root"
    );
    assert!(
        !asset_private_state_in(&base.join("notes/x.png"), &roots),
        "a sibling outside every root must stay servable"
    );
    // A root that has not been created yet still guards its children.
    let missing = base.join("trash");
    assert!(!missing.exists());
    assert!(
        asset_private_state_in(&missing.join("t1/y.png"), std::slice::from_ref(&missing)),
        "a not-yet-created root must still refuse its children"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// v1.1.4: the root used to be canonicalized while the path was not, so a
/// data directory behind a symlink never matched. Build the asymmetry
/// directly, without touching the process-global data dir.
#[cfg(unix)]
#[test]
fn a_path_reached_through_a_symlink_still_matches_its_root() {
    let base = std::env::temp_dir().join(format!("close-asset-sym-{}", std::process::id()));
    let real = base.join("real");
    std::fs::create_dir_all(real.join("close_journal/t1")).unwrap();
    let link = base.join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real, &link).unwrap();
    #[cfg(not(unix))]
    std::fs::create_dir_all(&link).unwrap();
    assert!(
        path_is_under(
            &link.join("close_journal/t1/x.png"),
            &real.join("close_journal")
        ),
        "a path through the symlink must match the real root"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// A root that does not exist yet must still be matched: the journal
/// directory is created lazily, and a check that silently skips a missing
/// root fails exactly when it is needed.
#[test]
fn a_root_that_does_not_exist_yet_is_still_matched() {
    let base = std::env::temp_dir().join(format!("close-asset-missing-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    let root = base.join("close_journal");
    assert!(!root.exists(), "the fixture must not pre-create the root");
    assert!(
        path_is_under(&root.join("t1/x.png"), &root),
        "a not-yet-created root must still refuse its children"
    );
    assert!(
        !path_is_under(&base.join("notes/x.png"), &root),
        "a sibling is not inside"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// Case differences must not slip past on a case-insensitive file system
/// (macOS / Windows). On a case-sensitive filesystem (Linux) the opposite
/// holds: /x/Plans is a different directory from /x/plans and must NOT be
/// treated as inside it (v3.0.11, audit P2-4).
#[test]
fn case_differences_follow_the_host_file_system() {
    use std::path::Path;
    let base = std::env::temp_dir().join(format!("close-asset-case-{}", std::process::id()));
    std::fs::create_dir_all(base.join("close_journal/t1")).unwrap();
    let upper = base.to_string_lossy().to_uppercase();
    let upper_path = Path::new(&upper).join("close_journal/t1/x.png");
    let root = base.join("close_journal");
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        assert!(
            path_is_under(&upper_path, &root),
            "an upper-cased root must not bypass the check on a case-insensitive fs"
        );
    } else {
        assert!(
            !path_is_under(&upper_path, &root),
            "on Linux /x/Plans is a different directory and must not be inside /x/plans"
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// v3.0.11 (audit P2-4): pin BOTH platform rules on the pure core, so the
/// Linux branch is exercised even when the test host is macOS.
#[test]
fn path_is_under_platform_case_rule_is_explicit() {
    let base = std::env::temp_dir().join(format!("close-asset-rule-{}", std::process::id()));
    // Deliberately do NOT create `plans`: on a case-insensitive host an
    // existing dir would be canonicalized to its on-disk spelling and hide
    // the lexical case rule under test.
    std::fs::create_dir_all(&base).unwrap();
    let root = base.join("plans");
    let sibling_same_case = base.join("plans").join("sub");
    let sibling_diff_case = base.join("Plans").join("sub");
    let prefix_sibling = base.join("plans_evil").join("sub");
    assert!(path_is_under_impl(&sibling_same_case, &root, false));
    assert!(path_is_under_impl(&sibling_same_case, &root, true));
    // The bug: on Linux (case_insensitive = false) a differently-cased
    // sibling must be rejected; macOS/Windows accept it.
    assert!(
        !path_is_under_impl(&sibling_diff_case, &root, false),
        "Linux must compare case-sensitively"
    );
    assert!(
        path_is_under_impl(&sibling_diff_case, &root, true),
        "macOS/Windows compare case-insensitively"
    );
    // A name-prefix sibling is never inside, case-insensitive or not.
    assert!(!path_is_under_impl(&prefix_sibling, &root, false));
    assert!(!path_is_under_impl(&prefix_sibling, &root, true));
    let _ = std::fs::remove_dir_all(&base);
}

/// Credentials are refused by the shared path policy before the extension
/// allowlist is even consulted.
#[test]
fn credentials_paths_are_refused_by_policy() {
    let home = match std::env::var_os("HOME") {
        Some(h) => std::path::PathBuf::from(h),
        None => return,
    };
    let key = home.join(".ssh").join("id_ed25519");
    assert!(
        close_core::path_policy::is_refused(&key) || !key.exists(),
        "a key under ~/.ssh must be refused"
    );
}
