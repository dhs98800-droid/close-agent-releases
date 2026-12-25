use super::*;

/// v1.0.73: serve a local image to the webview.
///
/// The chat renders `![alt](/abs/path/shot.png)`, but a webview cannot load
/// `file://` from an http origin, and the CSP has no `img-src file:`. Routing
/// through the backend also lets the built-in preview overlay reuse the same
/// URL it already has in the DOM.
///
/// Safety: the path must canonicalise (so `..` cannot escape), must be a
/// regular file, must pass the shared `path_policy` gate (system directories
/// and credential files are refused), must not be the agent's private state
/// (journal / trash / database / audit log), and must have an image-ish
/// extension. Anything else is refused rather than silently served.
/// Resolve a model-supplied asset path to something `canonicalize` can use.
///
/// Two shapes reach this route that a naive `PathBuf::from` gets wrong:
///
/// * `~/Desktop/a.png` — `canonicalize` does not expand `~`.
/// * `shot.png` / `./out/chart.png` — relative paths are resolved against the
///   server's cwd, which for the app bundle is `/`, so they 404'd and the
///   transcript rendered a broken image.
///
/// v1.0.87: both are normalised here so every caller agrees.
pub(super) fn resolve_asset_path(raw: &str) -> String {
    let raw = raw.trim();
    let expanded = if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        match std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            Some(home) => {
                let rest = raw.trim_start_matches('~').trim_start_matches(['/', '\\']);
                std::path::PathBuf::from(home)
                    .join(rest)
                    .to_string_lossy()
                    .to_string()
            }
            None => raw.to_string(),
        }
    } else {
        raw.to_string()
    };
    if std::path::Path::new(&expanded).is_absolute() {
        expanded
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(&expanded).to_string_lossy().to_string(),
            Err(_) => expanded,
        }
    }
}

/// `GET /api/asset/token?path=…` — mint a short-lived single-use capability
/// for one asset path (P2-3). Authenticated by the normal Bearer middleware;
/// the returned token is bound to the raw path and spent by `/api/asset`.
pub(super) async fn api_asset_token(
    State(state): State<Arc<ServerState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let raw = match q.get("path").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(s) => s.to_string(),
        None => return error_response(StatusCode::BAD_REQUEST, "missing_path", "path is required"),
    };
    let (token, expires_in_ms) = state.mint_asset_token(&raw);
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(serde_json::json!({
            "ok": true,
            "token": token,
            "expires_in_ms": expires_in_ms,
        })),
    )
        .into_response()
}

pub(super) async fn api_asset(
    State(state): State<Arc<ServerState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let requested_raw = match q.get("path").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(s) => s.to_string(),
        None => return (StatusCode::BAD_REQUEST, "missing path").into_response(),
    };
    // P2-3: when the request carries a one-time asset token, spend it and
    // require it to have been minted for this exact raw path. The Authorization
    // header path (API clients) has already been checked by api_auth.
    if let Some(tok) = q.get("asset_token") {
        if !state.consume_asset_token(tok, &requested_raw) {
            return error_response(
                StatusCode::UNAUTHORIZED,
                "invalid_asset_token",
                "asset token is missing, expired, already used, or bound to another path",
            );
        }
    }
    let raw = resolve_asset_path(&requested_raw);
    // v3.0.11 (audit P2-11): canonicalize, metadata and the file read (up to
    // 96 MB) are synchronous filesystem work that used to run on the async
    // worker and stall the SSE stream. Do the whole check + read off-reactor.
    let checked =
        tokio::task::spawn_blocking(move || -> Result<(&'static str, Vec<u8>), Response> {
            let canonical = std::fs::canonicalize(&raw)
                .map_err(|_| (StatusCode::NOT_FOUND, "not found").into_response())?;
            let meta = std::fs::metadata(&canonical)
                .map_err(|_| (StatusCode::NOT_FOUND, "not found").into_response())?;
            if !meta.is_file() {
                return Err((StatusCode::NOT_FOUND, "not a file").into_response());
            }
            let ext = canonical
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();
            if !ASSET_EXT_ALLOW.contains(&ext.as_str()) {
                return Err((StatusCode::FORBIDDEN, "extension not allowed").into_response());
            }
            // v1.0.93: the asset route used to require the path to sit under one of
            // four hard-coded roots (screenshots dir, the legacy tmp screenshot dir,
            // cwd, HOME). That list can never keep up with where an agent actually
            // writes a file: a PNG in /tmp, /opt, an external volume, or any path the
            // tools may legitimately reference was refused with 403 and the bubble
            // showed "Image unavailable" even though the file was right there. The
            // route now applies the SAME policy the tool layer applies
            // (`path_policy::is_refused`, below) and additionally refuses the agent's
            // private state. Anything the model is allowed to read, the user is
            // allowed to see.
            if asset_private_state(&canonical) {
                return Err((StatusCode::FORBIDDEN, "path not allowed").into_response());
            }
            // v1.0.73: the extension allowlist already rejects key material, but a
            // `.png` living inside `~/.ssh` would still slip through. Reuse the same
            // path policy `read_file` uses so the HTTP surface can never reach a
            // credentials file the agent itself is forbidden to open.
            if close_core::path_policy::is_refused(&canonical) {
                return Err((StatusCode::FORBIDDEN, "path not allowed").into_response());
            }
            // Guards the SSE thread from a multi-hundred-MB file read.
            if meta.len() > 96 * 1024 * 1024 {
                return Err((StatusCode::PAYLOAD_TOO_LARGE, "file too large").into_response());
            }
            let bytes = std::fs::read(&canonical)
                .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "read failed").into_response())?;
            let mime = match ext.as_str() {
                "png" => "image/png",
                "jpg" | "jpeg" => "image/jpeg",
                "gif" => "image/gif",
                "webp" => "image/webp",
                "avif" => "image/avif",
                "svg" => "image/svg+xml",
                "bmp" => "image/bmp",
                "ico" => "image/x-icon",
                "pdf" => "application/pdf",
                _ => "application/octet-stream",
            };
            Ok((mime, bytes))
        })
        .await;
    let (mime, bytes) = match checked {
        Ok(Ok(pair)) => pair,
        Ok(Err(resp)) => return resp,
        Err(e) => {
            tracing::error!(error = %e, "asset read task failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "read failed").into_response();
        }
    };
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=600"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // P2-4: an SVG opened as a top-level same-origin document would execute
    // embedded scripts with the app's origin. A lockdown CSP neutralises that
    // (default-src 'none' forbids script/frame/fetch; `sandbox` drops the
    // document into an opaque origin even when opened directly).
    if mime == "image/svg+xml" {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
        );
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("inline"),
        );
    }
    (StatusCode::OK, headers, bytes).into_response()
}

/// Roots an asset may be served from: the screenshot scratch directory, the
/// process working directory tree, and the user's home (generated artefacts
/// and project images live under one of the three).
/// True when `path` is inside the agent's own private state (journal, trash,
/// database, audit log). Those are declared untouchable and are never shown in
/// the UI, so the HTTP asset surface refuses them outright.
pub(crate) fn asset_private_state(path: &std::path::Path) -> bool {
    let mut roots: Vec<std::path::PathBuf> = vec![
        close_core::paths::journal_root(),
        close_core::paths::trash_root(),
        close_core::paths::database_path(),
        close_core::paths::audit_log_path(),
        // v3.0.6 (I-01): the config directory holds `config.toml`, and the
        // Settings → "show the plaintext key" button writes an UNMASKED API key
        // into it. It is the single most sensitive text file on the machine for
        // this process, so it belongs to "private state" even though it lives in
        // the config tree rather than the data tree.
        close_core::paths::config_root(),
    ];
    // The `-wal` / `-shm` companions of the SQLite database.
    let db = close_core::paths::database_path();
    let db_name = db
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if !db_name.is_empty() {
        if let Some(parent) = db.parent() {
            roots.push(parent.join(format!("{db_name}-wal")));
            roots.push(parent.join(format!("{db_name}-shm")));
        }
    }
    // Logs live next to the audit log.
    roots.push(close_core::paths::data_root().join("logs"));
    asset_private_state_in(path, &roots)
}

/// The comparison itself, with the roots injected so a test can drive the same
/// code path the handler uses (the env-derived roots are process-global).
pub(super) fn asset_private_state_in(path: &std::path::Path, roots: &[std::path::PathBuf]) -> bool {
    roots.iter().any(|root| path_is_under(path, root))
}

/// Canonicalize the deepest existing ancestor and append the rest.
///
/// A plain canonicalize() fails for a path that does not exist yet (a journal
/// file before it is written) and for a root that has not been created, which
/// is exactly when a check like this matters most.
pub(super) fn resolve_deepest(p: &std::path::Path) -> std::path::PathBuf {
    let absolute = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .join(p)
    };
    if let Ok(c) = absolute.canonicalize() {
        return c;
    }
    let mut existing = absolute.clone();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(c) = existing.canonicalize() {
            let mut out = c;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (
            existing.file_name().map(|n| n.to_os_string()),
            existing.parent(),
        ) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => return absolute,
        }
    }
}

/// Component-wise containment after resolving BOTH sides.
///
/// v1.1.4: the old code canonicalized the root only, so a data directory that
/// sits under a symlink (/tmp -> /private/tmp on macOS) never matched the path
/// the request carried, and a root that did not exist yet was skipped entirely.
///
/// v3.0.11 (audit P2-4): the case-insensitive fallback is only correct where
/// the filesystem is case-insensitive (macOS / Windows). On Linux /x/Plans is
/// a DIFFERENT directory from /x/plans; lower-casing both sides there made a
/// sibling that merely differed in case look "inside" the root.
pub(super) fn path_is_under(path: &std::path::Path, root: &std::path::Path) -> bool {
    path_is_under_impl(
        path,
        root,
        cfg!(any(target_os = "macos", target_os = "windows")),
    )
}

/// Dependency-injected core of [`path_is_under`] so the platform rule can be
/// pinned without relying on the host filesystem's case sensitivity.
pub(super) fn path_is_under_impl(
    path: &std::path::Path,
    root: &std::path::Path,
    case_insensitive: bool,
) -> bool {
    let target = resolve_deepest(path);
    let root = resolve_deepest(root);
    if target.starts_with(&root) {
        return true;
    }
    if !case_insensitive {
        return false;
    }
    // macOS and Windows file systems are case-insensitive; comparing the
    // rendered paths the same way keeps /TMP from slipping past /tmp.
    let t = target.to_string_lossy().to_lowercase();
    let r = root.to_string_lossy().to_lowercase();
    t == r || t.starts_with(&format!("{r}/")) || t.starts_with(&format!("{r}\\"))
}

pub(super) async fn serve_embedded_asset(Path(name): Path<String>) -> Response {
    let path = format!("/{name}");
    match embedded_asset(&path) {
        // v1.0.116: no cache headers at all meant the engine's heuristic
        // freshness rule could serve the *previous* release's CSS/JS after an
        // upgrade — the port and path are identical across versions, so the
        // cache key matched and the old UI survived the relaunch. These are a
        // few hundred KB read straight out of the binary; never cache them.
        Some(asset) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, asset.content_type),
                (header::CACHE_CONTROL, "no-store"),
            ],
            asset.source,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// P18 task 1: serve a synthesized notification sound (ask/done/error).
pub(super) async fn api_sound(Path(name): Path<String>) -> Response {
    if !matches!(name.as_str(), "ask" | "done" | "error") {
        return error_response(StatusCode::NOT_FOUND, "not_found", "unknown sound");
    }
    let path = close_core::sounds::sounds_dir().join(format!("{name}.wav"));
    match std::fs::read(&path) {
        Ok(bytes) => (StatusCode::OK, [(header::CONTENT_TYPE, "audio/wav")], bytes).into_response(),
        Err(_) => error_response(StatusCode::NOT_FOUND, "not_found", "sound file missing"),
    }
}

/// POST /api/cli/open — launch the real Close CLI in a separate terminal window
/// beside the GUI. This is the "true CLI" mode: the GUI stays as-is for
/// settings; the CLI is a genuine command-line experience. Locates `close.exe`
/// next to the app exe, in bundled resources, or in the dev target dir.
pub(super) async fn api_cli_open() -> Response {
    // v1.0.70 (audit B-07): the old body hard-coded `close.exe`, so on macOS —
    // where the binary is `close` and lives in Contents/Resources/close-cli/ —
    // this endpoint always answered "could not find close.exe". Discovery now
    // goes through the shared RuntimeLocator.
    let resolution = close_core::runtime_locator::close_cli();
    let Some(cli) = resolution.path.clone() else {
        let name = close_core::runtime_locator::exe_name("close");
        return error_response(
            StatusCode::NOT_FOUND,
            "cli_not_found",
            &format!(
                "Could not find the `{name}` command-line program. Build close-cli first, \
                 or place it next to the application. Searched: {}",
                resolution.searched_summary()
            ),
        );
    };
    // Spawn close.exe directly in its OWN new console window (CREATE_NEW_CONSOLE).
    // Wrapping in `cmd /k` would inherit the GUI parent's hidden console and the
    // TUI would not get a real TTY; direct spawn + new console works reliably.
    let mut cmd = std::process::Command::new(&cli);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x00000010); // CREATE_NEW_CONSOLE
    }
    match cmd.spawn() {
        Ok(_) => Json(crate::dto::ApiOk {
            ok: true,
            task_id: None,
        })
        .into_response(),
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "cli_spawn_failed",
            &format!("Failed to start CLI terminal: {e}"),
        ),
    }
}
