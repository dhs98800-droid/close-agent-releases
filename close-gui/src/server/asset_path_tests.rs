use super::resolve_asset_path;

/// v1.0.87: the three path shapes that actually reach /api/asset.
#[test]
fn asset_path_resolution_handles_the_three_shapes() {
    // Absolute: untouched. The POSIX spelling only exists on a POSIX host;
    // Windows resolves it against the current drive.
    #[cfg(unix)]
    assert_eq!(resolve_asset_path("/tmp/a.png"), "/tmp/a.png");

    // Tilde: expanded to $HOME, never left starting with '~'.
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"));
    if let Ok(home) = home {
        let got = resolve_asset_path("~/Pictures/a.png");
        assert!(
            got.starts_with(&home),
            "tilde path should expand under HOME, got {got}"
        );
        assert!(got.ends_with("Pictures/a.png"), "got {got}");
    }

    // Relative: made absolute so canonicalize resolves it deterministically.
    let rel = resolve_asset_path("out/chart.png");
    assert!(
        std::path::Path::new(&rel).is_absolute(),
        "relative path must be made absolute, got {rel}"
    );
    assert!(rel.ends_with("out/chart.png"), "got {rel}");
}
