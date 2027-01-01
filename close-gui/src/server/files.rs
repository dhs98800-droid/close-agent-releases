use super::*;

/// Resolve a model-supplied path to something that exists on disk before the
/// preview route touches it (v1.0.77).
///
/// The bug this fixes: Plan mode instructs the model to emit
/// `[PLAN_COMPLETE: plans/xxx.md]` — a **relative** path. `write_file` resolves
/// that through `journal::resolve_plans_path` into `<data>/plans/xxx.md`, so the
/// write succeeds, but the `plan_complete` event carries the raw relative string.
/// The preview request therefore arrived as `?path=plans/xxx.md` and
/// `Path::exists()` was evaluated against the GUI process CWD, which never
/// contains it → HTTP 404 → the drawer rendered "not_found". Tool cards reach
/// the same route via `readFileContent`, so this one helper repairs every
/// preview entry point at once.
///
/// Order matters: an existing absolute path always wins (the file tree and the
/// asset route hand us real absolute paths), and `plans/` is checked before a
/// generic workspace join so a workspace that happens to contain its own
/// `plans/` directory cannot shadow the real plan store.
pub(super) fn resolve_preview_path(raw: &str) -> std::path::PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from);
    let workspace = close_core::config::Config::load_auto()
        .tools
        .allowed_dirs
        .first()
        .cloned();
    resolve_preview_path_in(
        raw,
        home.as_deref(),
        &close_core::journal::plans_dir(),
        workspace.as_deref(),
    )
}

/// Dependency-injected core of [`resolve_preview_path`] so it can be tested
/// without mutating process-wide environment variables.
pub(super) fn resolve_preview_path_in(
    raw: &str,
    home: Option<&std::path::Path>,
    plans: &std::path::Path,
    workspace: Option<&std::path::Path>,
) -> std::path::PathBuf {
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return std::path::PathBuf::from(raw);
    }

    // `~` / `~/x` — the model likes shell-style shorthands.
    if let Some(home) = home {
        if s == "~" {
            s = home.to_string_lossy().to_string();
        } else if let Some(rest) = s.strip_prefix("~/") {
            s = home.join(rest).to_string_lossy().to_string();
        }
    }

    let direct = std::path::PathBuf::from(&s);
    if direct.is_absolute() && direct.exists() {
        return direct;
    }

    // Plan store: accepts `plans/x.md`, `./plans/x.md` and bare `plans`.
    let rel = s.trim_start_matches("./").replace('\\', "/");
    if rel == "plans" || rel.starts_with("plans/") {
        let body = rel.trim_start_matches("plans");
        let rest = body.trim_start_matches('/');
        let candidate = if rest.is_empty() {
            plans.to_path_buf()
        } else {
            let safe = rest
                .split('/')
                .filter(|c| !c.is_empty())
                .all(|c| c != "." && c != "..");
            if safe {
                plans.join(rest)
            } else {
                plans.to_path_buf()
            }
        };
        if candidate.exists() {
            return candidate;
        }
    }

    if direct.exists() {
        return direct;
    }

    // Workspace root (first allowed dir), then the plan store by bare name.
    if let Some(ws) = workspace {
        let candidate = ws.join(&s);
        if candidate.exists() {
            return candidate;
        }
    }
    let bare = plans.join(&s);
    if bare.exists() {
        return bare;
    }

    direct
}

/// GET /api/files?path=... — list the workspace directory tree (P8 task 7).
/// Paths are relativized to the workspace root for display.
pub(super) async fn api_files_tree(
    State(state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let root = params
        .get("path")
        .cloned()
        .filter(|p| !p.is_empty())
        .or_else(|| {
            close_core::config::Config::load_auto()
                .tools
                .allowed_dirs
                .first()
                .map(|p| p.to_string_lossy().to_string())
        })
        .unwrap_or_else(|| ".".to_string());
    let root_path = std::path::PathBuf::from(&root);
    let root_name = root_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| root.clone());

    // v3.0.6 (I-31): a budget, not just a depth limit. `?path=/` used to walk
    // four levels of the entire disk and serialize every entry into one JSON
    // body — hundreds of MB, built synchronously on the async handler thread, so
    // the SSE stream and every API stalled with it. The walk stops when the
    // budget is spent and the response says so (see `tree_truncated`).
    fn build_tree(
        dir: &std::path::Path,
        depth: usize,
        budget: &mut usize,
    ) -> Vec<serde_json::Value> {
        if depth > 4 || *budget == 0 {
            return Vec::new();
        }
        let mut entries = Vec::new();
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .map(|rd| rd.filter_map(|e| e.ok()).take(*budget).collect())
            .unwrap_or_default();
        names.sort_by_key(|e| {
            (
                e.file_type().ok().map(|t| t.is_dir()).unwrap_or(false),
                e.file_name(),
            )
        });
        for entry in names {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            let path = entry.path();
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                *budget = budget.saturating_sub(1);
                entries.push(serde_json::json!({
                    "name": name,
                    "path": path.to_string_lossy(),
                    "type": "dir",
                    "children": build_tree(&path, depth + 1, budget),
                }));
            } else {
                entries.push(serde_json::json!({
                    "name": name,
                    "path": path.to_string_lossy(),
                    "type": "file",
                }));
            }
        }
        entries
    }

    // v3.0.11 (audit P2-1/P2-11): the tree route used to accept ANY absolute
    // path and walk it synchronously on the async worker. It now applies the
    // SAME policy as /api/files/content (path_policy + private state +
    // preview_roots) so it cannot enumerate arbitrary directories, and the
    // whole walk runs on the blocking pool.
    let walk_root = root_path.clone();
    let built = tokio::task::spawn_blocking(
        move || -> Result<(Vec<serde_json::Value>, bool), Response> {
            let canonical = std::fs::canonicalize(&walk_root).map_err(|_| {
                error_response(StatusCode::NOT_FOUND, "not_found", "folder not found")
            })?;
            if !canonical.is_dir() {
                return Err(error_response(
                    StatusCode::NOT_FOUND,
                    "not_found",
                    "folder not found",
                ));
            }
            if asset_private_state(&canonical) || close_core::path_policy::is_refused(&canonical) {
                return Err(error_response(
                    StatusCode::FORBIDDEN,
                    "path_not_allowed",
                    "this path is not readable through the file API",
                ));
            }
            if !preview_path_allowed(&canonical, &preview_roots()) {
                return Err(error_response(
                    StatusCode::FORBIDDEN,
                    "outside_workspace",
                    "the file tree serves the workspace, the plan store and attachments only",
                ));
            }
            let mut budget = MAX_TREE_ENTRIES;
            let tree = build_tree(&walk_root, 0, &mut budget);
            Ok((tree, budget == 0))
        },
    )
    .await;
    let (tree, tree_truncated) = match built {
        Ok(Ok(v)) => v,
        Ok(Err(resp)) => return resp,
        Err(e) => {
            tracing::error!(error = %e, "file tree task failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "read_failed",
                "failed to list the folder",
            );
        }
    };
    let _ = &state;
    Json(serde_json::json!({
        "ok": true,
        "root": root_name,
        "root_path": root,
        // v3.0.6 (I-31): the tree is bounded, and the answer says whether it
        // was cut — a short list must never be mistaken for the whole folder.
        "tree_truncated": tree_truncated,
        "tree": tree,
    }))
    .into_response()
}

/// Read at most `MAX_PREVIEW_TEXT_BYTES + 4` bytes (enough to detect overflow
/// and to see whether byte `MAX_PREVIEW_TEXT_BYTES` continues a character) and
/// return `(content, truncated)`. Runs inside `spawn_blocking` at its call sites.
pub(super) fn read_preview_text_blocking(
    path: &std::path::Path,
) -> std::io::Result<(String, bool)> {
    use std::io::Read;
    const MAX: usize = MAX_PREVIEW_TEXT_BYTES;
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take((MAX + 4) as u64).read_to_end(&mut buf)?;
    let truncated = buf.len() > MAX;
    let end = if truncated {
        let mut end = MAX;
        // buf[end] exists because buf.len() > MAX. If byte MAX is a UTF-8
        // continuation byte (0b10xx_xxxx), MAX sits inside a character: walk
        // back to that character's leading byte and cut BEFORE it.
        while end > 0 && (buf[end] & 0xC0) == 0x80 {
            end -= 1;
        }
        end
    } else {
        buf.len()
    };
    Ok((String::from_utf8_lossy(&buf[..end]).into_owned(), truncated))
}

/// The roots `GET /api/files/content` may serve from.
///
/// The preview is a *conversation* surface — a file the agent just wrote (the
/// configured workspace), a plan it saved, an attachment the user uploaded — not
/// a file browser. Anything outside these roots is refused rather than served;
/// see `api_files_content` for why that matters.
pub(super) fn preview_roots() -> Vec<std::path::PathBuf> {
    let cfg = close_core::config::Config::load_auto();
    let mut roots: Vec<std::path::PathBuf> = cfg
        .tools
        .allowed_dirs
        .iter()
        .filter(|d| !d.as_os_str().is_empty())
        .cloned()
        .collect();
    // No configured workspace: the agent works in the process cwd, and that is
    // what `/api/files` reports as its root too.
    if roots.is_empty() {
        if let Ok(cwd) = std::env::current_dir() {
            roots.push(cwd);
        }
    }
    roots.push(close_core::paths::plans_dir());
    roots.push(close_core::paths::attachments_dir());
    roots
}

/// True when `path` (already canonical) sits under one of `roots` after both
/// sides are resolved (component-wise, so `/a/bc` is not inside `/a/b`).
pub(super) fn preview_path_allowed(path: &std::path::Path, roots: &[std::path::PathBuf]) -> bool {
    roots.iter().any(|root| path_is_under(path, root))
}

/// GET /api/files/content?path=... — preview a text file (or image via /files/img).
///
/// v3.0.6 (I-01): this route used to be the one path-reading endpoint with NO
/// policy at all — `resolve_preview_path` passed any absolute path through and
/// the handler only checked `exists()`. Any holder of the API token could
/// therefore read `~/.ssh/id_ed25519`, `~/.aws/credentials`, or
/// `<config>/config.toml` (the file Settings → "show the plaintext key" writes
/// an unmasked API key into). `/api/asset` has treated its checks as a
/// non-negotiable contract since v1.0.73; this route now applies the same two
/// and adds the third that a preview needs:
///
///   1. `path_policy::is_refused` — never a credential file or a system tree;
///   2. `asset_private_state` — never the agent's own private state (journal,
///      trash, database, audit log, logs, and the config dir holding the key);
///   3. `preview_roots` — only the workspace, the plan store and the attachment
///      store, so "read any local text file" is no longer expressible here.
///
/// The pre-image side of a review diff is served by `api_preimage`, which
/// resolves the backup through the task's own manifest instead of taking a path.
pub(super) async fn api_files_content(Query(params): Query<HashMap<String, String>>) -> Response {
    let path = params.get("path").cloned().unwrap_or_default();
    if path.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "missing_path", "path is required");
    }
    // v1.0.77: resolve relative / `~` / `plans/...` paths before the existence
    // check. See `resolve_preview_path` for the plan-mode story.
    let p = resolve_preview_path(&path);
    if !p.exists() || !p.is_file() {
        return error_response(StatusCode::NOT_FOUND, "not_found", "file not found");
    }
    // Judged on the RESOLVED path: a symlink inside the workspace is exactly the
    // case where the requested name lies about where the bytes live.
    let p = match std::fs::canonicalize(&p) {
        Ok(c) => c,
        Err(_) => return error_response(StatusCode::NOT_FOUND, "not_found", "file not found"),
    };
    if asset_private_state(&p) || close_core::path_policy::is_refused(&p) {
        return error_response(
            StatusCode::FORBIDDEN,
            "path_not_allowed",
            "this path is not readable through the preview API",
        );
    }
    if !preview_path_allowed(&p, &preview_roots()) {
        return error_response(
            StatusCode::FORBIDDEN,
            "outside_workspace",
            "the preview API serves the workspace, the plan store and attachments only",
        );
    }
    let is_image = matches!(
        p.extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase()
            .as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg"
    );
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if is_image {
        let mime = match p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase()
            .as_str()
        {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "svg" => "image/svg+xml",
            _ => "image/*",
        };
        // v3.0.6 (I-31): check the SIZE before reading. v3.0.11 (audit P2-11):
        // the metadata check, the read and the base64 encode all run on the
        // blocking pool — a 32 MB image used to stall the async worker.
        let img_path = p.clone();
        let read =
            tokio::task::spawn_blocking(move || -> Result<Option<String>, std::io::Error> {
                if let Ok(meta) = std::fs::metadata(&img_path) {
                    if meta.len() > MAX_PREVIEW_IMAGE_BYTES {
                        return Ok(None);
                    }
                }
                let bytes = std::fs::read(&img_path)?;
                use base64::Engine;
                Ok(Some(
                    base64::engine::general_purpose::STANDARD.encode(&bytes),
                ))
            })
            .await;
        match read {
            Ok(Ok(Some(b64))) => {
                return Json(serde_json::json!({ "ok": true, "image": format!("data:{mime};base64,{b64}"), "name": name })).into_response();
            }
            Ok(Ok(None)) => {
                return error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "image_too_large",
                    "this image is too large to preview",
                );
            }
            Ok(Err(e)) => {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "read_failed",
                    &e.to_string(),
                );
            }
            Err(e) => {
                tracing::error!(error = %e, "preview image read task failed");
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "read_failed",
                    "failed to read image",
                );
            }
        }
    }
    // v3.0.11 (audit P2-3/P2-11): bounded, byte-consistent, lossy text preview
    // computed off the async worker.
    let text_path = p.clone();
    let read = tokio::task::spawn_blocking(move || read_preview_text_blocking(&text_path)).await;
    match read {
        Ok(Ok((content, truncated))) => Json(serde_json::json!({
            "ok": true,
            "content": content,
            "truncated": truncated,
            "name": name,
        }))
        .into_response(),
        Ok(Err(e)) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "read_failed",
            &e.to_string(),
        ),
        Err(e) => {
            tracing::error!(error = %e, "preview read task failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "read_failed",
                "failed to read file",
            )
        }
    }
}

/// GET /api/preimage?task=<task id>&path=<original path> — the "before" side of
/// a review diff.
///
/// `api_files_content` refuses the agent's private state, and the journal (where
/// pre-images live) is part of it. The review pane still has to show what a
/// modified file looked like, so this route serves exactly ONE thing: the backup
/// copy that the named task's own manifest recorded for the named path. There is
/// no way to ask it for a path the manifest does not already point at, and the
/// read is confined to that task's journal directory — the request cannot name a
/// file, only a (task, original path) pair.
///
/// `session` may replace `task`: the newest task of that conversation that
/// recorded a pre-image for the path wins. A tool card rendered from history has
/// no task id at hand, and showing "no diff" there would be a worse answer than
/// looking the pair up the same way `/api/deliverables` does.
pub(super) async fn api_preimage(Query(q): Query<HashMap<String, String>>) -> Response {
    let path = q.get("path").cloned().unwrap_or_default();
    if path.trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "missing_path", "path is required");
    }
    let wanted = close_core::path_policy::identity_key(std::path::Path::new(&path));
    let backup_for = |task: &str| -> Option<std::path::PathBuf> {
        let manifest = close_core::journal::load_manifest(task).ok()?;
        manifest
            .changes
            .iter()
            .filter_map(|c| c.backup_path.as_ref().map(|b| (c, b)))
            .find(|(c, _)| close_core::path_policy::identity_key(&c.path) == wanted)
            .map(|(_, b)| b.clone())
    };
    let (task_id, backup) = if let Some(t) = q
        .get("task")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        // A task id is a single path component; refuse anything that could walk.
        if !is_task_id_component(&t) {
            return error_response(
                StatusCode::BAD_REQUEST,
                "bad_task",
                "task must be a task id",
            );
        }
        match backup_for(&t) {
            Some(b) => (t, b),
            None => {
                return error_response(
                    StatusCode::NOT_FOUND,
                    "no_preimage",
                    "this task recorded no pre-image for that path",
                )
            }
        }
    } else if let Some(s) = q
        .get("session")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        let ledger = close_core::task_ledger::TaskLedger::default_ledger();
        let mut rows: Vec<_> = ledger
            .list(1000)
            .into_iter()
            .filter(|r| r.session_id == s)
            .collect();
        rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        let found = rows
            .iter()
            .find_map(|r| backup_for(&r.id).map(|b| (r.id.clone(), b)));
        match found {
            Some(pair) => pair,
            None => {
                return error_response(
                    StatusCode::NOT_FOUND,
                    "no_preimage",
                    "this conversation recorded no pre-image for that path",
                )
            }
        }
    } else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing_scope",
            "task or session is required",
        );
    };
    // v3.0.11 (audit P2-3/P2-11): canonicalize, containment, policy and the
    // bounded text read run on the blocking pool, with the SAME byte-based
    // truncation + lossy UTF-8 rule as /api/files/content.
    let backup_path = backup;
    let task_for_check = task_id.clone();
    let read = tokio::task::spawn_blocking(move || -> Result<(String, bool, String), Response> {
        let canonical = std::fs::canonicalize(&backup_path).map_err(|_| {
            error_response(StatusCode::NOT_FOUND, "not_found", "pre-image not found")
        })?;
        // Belt and braces: the manifest said this is the backup, and it must
        // also physically live in THIS task's journal directory.
        if !path_is_under(
            &canonical,
            &close_core::journal::journal_dir(&task_for_check),
        ) {
            return Err(error_response(
                StatusCode::FORBIDDEN,
                "path_not_allowed",
                "the pre-image is outside the task journal",
            ));
        }
        if close_core::path_policy::is_refused(&canonical) {
            return Err(error_response(
                StatusCode::FORBIDDEN,
                "path_not_allowed",
                "this path is not readable through the preview API",
            ));
        }
        let (content, truncated) = read_preview_text_blocking(&canonical).map_err(|e| {
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "read_failed",
                &e.to_string(),
            )
        })?;
        let name = canonical
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        Ok((content, truncated, name))
    })
    .await;
    let (content, truncated, name) = match read {
        Ok(Ok(v)) => v,
        Ok(Err(resp)) => return resp,
        Err(e) => {
            tracing::error!(error = %e, "pre-image read task failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "read_failed",
                "failed to read the pre-image",
            );
        }
    };
    Json(serde_json::json!({
        "ok": true,
        "content": content,
        "truncated": truncated,
        "task_id": task_id,
        "name": name,
    }))
    .into_response()
}

/// A task id from a request must be ONE safe path component: task ids are
/// directory names under the journal/trash roots. Reject separators, NUL,
/// parent/self traversal and drive/ADS colons on every platform.
pub(super) fn is_task_id_component(task_id: &str) -> bool {
    !task_id.is_empty()
        && task_id != "."
        && !task_id.contains('/')
        && !task_id.contains('\\')
        && !task_id.contains("..")
        && !task_id.contains('\0')
        && !task_id.contains(':')
}

/// POST /api/upload —save an attachment (file or image) under
/// `<data_root>/attachments/<session_id>/` and return its stored path + mime.
/// multipart field: "file"; query/header session_id optional.
pub(super) async fn api_upload(
    State(state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
    mut multipart: axum::extract::Multipart,
) -> Response {
    let session = params
        .get("session_id")
        .cloned()
        .or_else(|| state.active_session_id().as_str().to_string().into())
        .unwrap_or_else(|| "default".to_string());
    let session = sanitize_session_id(&session);

    let mut saved = Vec::new();
    let mut received = 0usize;
    loop {
        // FIX: surface multipart read errors (e.g. the body-limit rejection)
        // instead of swallowing them via `unwrap_or(None)` — otherwise an
        // oversized/failed upload looked like "no file provided".
        let mut field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(e) => {
                let msg = e.to_string();
                let too_large = msg.to_lowercase().contains("length limit")
                    || msg.to_lowercase().contains("too large");
                let status = if too_large {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::BAD_REQUEST
                };
                let code = if too_large {
                    "upload_too_large"
                } else {
                    "upload_failed"
                };
                return error_response(status, code, &msg);
            }
        };
        received += 1;
        if received > MAX_UPLOAD_FILES {
            return error_response(
                StatusCode::BAD_REQUEST,
                "too_many_files",
                &format!("at most {MAX_UPLOAD_FILES} files per upload"),
            );
        }
        let file_name = field.file_name().unwrap_or("upload.bin").to_string();
        let client_type = field
            .content_type()
            .unwrap_or("application/octet-stream")
            .to_string();
        // v3.0.11 (audit P2-2): stream the field chunk by chunk and refuse as
        // soon as ONE FILE crosses its ceiling. `field.bytes()` buffered the
        // whole multipart request (up to 512 MB) before the 200 MB check ran,
        // so an oversized upload was fully materialised first.
        let mut data: Vec<u8> = Vec::new();
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    if (data.len() as u64).saturating_add(chunk.len() as u64)
                        > MAX_UPLOAD_FILE_BYTES
                    {
                        return error_response(
                            StatusCode::PAYLOAD_TOO_LARGE,
                            "upload_too_large",
                            &format!(
                                "one file may be at most {} MB",
                                MAX_UPLOAD_FILE_BYTES / (1024 * 1024)
                            ),
                        );
                    }
                    data.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) => {
                    let msg = e.to_string();
                    let too_large = msg.to_lowercase().contains("length limit")
                        || msg.to_lowercase().contains("too large");
                    let (status, code) = if too_large {
                        (StatusCode::PAYLOAD_TOO_LARGE, "upload_too_large")
                    } else {
                        (StatusCode::BAD_REQUEST, "upload_failed")
                    };
                    return error_response(status, code, &msg);
                }
            }
        }
        if data.is_empty() {
            return error_response(
                StatusCode::BAD_REQUEST,
                "empty_file",
                &format!("empty file: {file_name} has 0 bytes; upload a non-empty file"),
            );
        }
        // v1.0.59: never trust a generic/empty client type — infer it from the
        // extension then magic bytes so images reach vision and documents are
        // recognised. A wrong type must not hide the attachment from the model.
        let content_type = if client_type.is_empty() || client_type == "application/octet-stream" {
            close_core::document::mime_for(&file_name, &data).unwrap_or(client_type)
        } else {
            client_type
        };
        let sanitized = sanitize_filename(&file_name);
        let dir = close_core::journal::attachments_dir().join(&session);
        let unique = format!("{}_{sanitized}", uuid::Uuid::new_v4());
        let path = dir.join(&unique);
        // v1.0.81: write off the reactor thread. `data` can be hundreds of MB,
        // and this handler lives on the shared server runtime — a blocking
        // write here stalled the event stream for the whole upload.
        let size = data.len();
        let write_path = path.clone();
        // v3.0.11 (audit P2-2): move the buffer into the blocking write instead
        // of cloning it — `data.clone()` held a second full copy at peak.
        let write_data = data;
        let written = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            std::fs::create_dir_all(&write_path.parent().unwrap_or(&write_path))?;
            std::fs::write(&write_path, &write_data)
        })
        .await;
        match written {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "upload_failed",
                    &e.to_string(),
                )
            }
            Err(e) => {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "upload_failed",
                    &format!("upload task failed: {e}"),
                )
            }
        }
        saved.push(serde_json::json!({
            "path": path.to_string_lossy(),
            "name": file_name,
            "mime": content_type,
            "size": size,
        }));
    }

    if saved.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "no_file", "no file provided");
    }
    Json(serde_json::json!({ "ok": true, "files": saved })).into_response()
}

/// Sanitize an upload filename: strip path separators / control chars.
pub(crate) fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['\\', '/']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "upload.bin".to_string()
    } else {
        cleaned.to_string()
    }
}

/// Sanitize a session id used as a directory name for attachments: strip path
/// separators / traversal so `../` cannot escape the attachments directory.
pub(crate) fn sanitize_session_id(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('.').to_string();
    if cleaned.is_empty() {
        "default".to_string()
    } else {
        cleaned
    }
}

/// Load the config for a handler that is going to SAVE it.
///
/// v1.0.121 (review P0-1): using `unwrap_or_default()` here meant a config file
/// with one TOML error (a duplicated `[model]`) turned into a DEFAULT config that
/// was written straight back — the user's key, profiles and workspace vanished,
/// and the next launch looked like "settings reset themselves". A write path must
/// surface the parse error and refuse, not guess.
/// GET /api/image — the image-generation settings, WITHOUT the key.
///
/// v3.0 R2-E: the panel needs to know whether a key exists, not what it is.
/// `api_key` never leaves the process: the field is `has_key: bool`.
pub(super) async fn api_image_get(State(_state): State<Arc<ServerState>>) -> Response {
    let cfg = close_core::config::Config::load_auto();
    Json(serde_json::json!({
        "ok": true,
        "base_url": cfg.image.base_url,
        "model": cfg.image.model,
        "size": cfg.image.size,
        "has_key": !cfg.image.api_key.trim().is_empty(),
        "configured": cfg.image.is_configured(),
    }))
    .into_response()
}

/// PUT /api/image — write the [image] section.
///
/// `api_key` is only overwritten when the request actually carries one, so
/// re-saving the panel after editing the model does not wipe the key (the
/// panel never receives it back, so it cannot send it again).
pub(super) async fn api_image_put(
    State(_state): State<Arc<ServerState>>,
    Json(req): Json<serde_json::Value>,
) -> Response {
    let mut cfg = match load_cfg_for_write() {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if let Some(v) = req.get("base_url").and_then(|v| v.as_str()) {
        cfg.image.base_url = v.trim().to_string();
    }
    if let Some(v) = req.get("model").and_then(|v| v.as_str()) {
        cfg.image.model = v.trim().to_string();
    }
    if let Some(v) = req.get("size").and_then(|v| v.as_str()) {
        cfg.image.size = v.trim().to_string();
    }
    if let Some(v) = req.get("api_key").and_then(|v| v.as_str()) {
        if !v.trim().is_empty() {
            cfg.image.api_key = v.trim().to_string();
        }
    }
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    if let Err(e) = cfg.save(&path) {
        tracing::error!(error = %e, "failed to save image settings");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "save_failed",
            "failed to save image settings",
        );
    }
    // Deliberately no key in this line.
    tracing::info!(
        configured = cfg.image.is_configured(),
        model = %cfg.image.model,
        "image settings updated"
    );
    Json(crate::dto::ApiOk {
        ok: true,
        task_id: None,
    })
    .into_response()
}

/// POST /api/image/test — can this endpoint make a picture, right now?
///
/// The panel's "Test connection" button. It performs the SAME call the tool does, so a
/// green result here means the tool will work, and a red one names the rung.
/// The body is never returned to the client; only a verdict and a short reason.
pub(super) async fn api_image_test(State(_state): State<Arc<ServerState>>) -> Response {
    let cfg = close_core::config::Config::load_auto();
    if !cfg.image.is_configured() {
        return Json(serde_json::json!({
            "ok": true,
            "configured": false,
            "result": false,
            "reason": "not configured: fill in the endpoint and model first",
        }))
        .into_response();
    }
    let image = cfg.image.clone();
    let verdict =
        tokio::task::spawn_blocking(move || close_core::tools::generate_image::probe(&image))
            .await
            .unwrap_or_else(|e| Err(format!("probe task failed: {e}")));
    match verdict {
        Ok(bytes) => Json(serde_json::json!({
            "ok": true,
            "configured": true,
            "result": true,
            "bytes": bytes,
            "reason": format!("can generate (received {bytes} bytes of image)"),
        }))
        .into_response(),
        Err(e) => Json(serde_json::json!({
            "ok": true,
            "configured": true,
            "result": false,
            "reason": e,
        }))
        .into_response(),
    }
}
