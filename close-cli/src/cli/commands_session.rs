use super::*;

/// `~`-abbreviated path, so listings never print a home directory in full.
pub(super) fn tilde(p: &std::path::Path) -> String {
    // v5.3.1 (B-11): HOME on POSIX, USERPROFILE on Windows, path-aware so a
    // sibling such as /home2 is never shortened by a string prefix match.
    let home = close_core::paths::home_dir();
    match p.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

pub(super) fn cmd_close(
    goal: Option<&str>,
    fresh: bool,
    status: bool,
    wait: bool,
    json: bool,
) -> anyhow::Result<()> {
    // v5.0.0: a live desktop app keeps the HTTP path; without one the CLI runs
    // Close mode locally against the shared SQLite store — no GUI required.
    let app = match running_app() {
        Ok(app) => app,
        Err(_) => return cmd_close_local(goal, fresh, status, wait, json),
    };
    // Open (or reuse) the ONE Close conversation; --new asks for a fresh one,
    // the same `?new=1` the sidebar's "New task -> Close" sends.
    let open_url = if fresh {
        format!("{}/api/close/session?new=1", app.base)
    } else {
        format!("{}/api/close/session", app.base)
    };
    let opened_resp = app
        .client
        .post(open_url)
        .bearer_auth(&app.token)
        .send()?;
    let opened_code = opened_resp.status();
    let opened: serde_json::Value = opened_resp.json().unwrap_or(serde_json::Value::Null);
    if !opened_code.is_success() || opened.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        anyhow::bail!(
            "could not open a Close conversation (HTTP {}): {}",
            opened_code.as_u16(),
            opened
                .get("message")
                .or_else(|| opened.get("error"))
                .and_then(|v| v.as_str())
                .unwrap_or("no detail")
        );
    }
    let sid = opened
        .get("session_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("the app did not return a Close session"))?
        .to_string();

    if status {
        // v3.1.2 follow-up: a server error used to be parsed as JSON without
        // looking at its status, so HTTP 500 fell into the "no item yet" branch
        // and told the user the Close conversation was empty.
        let state_resp = app
            .client
            .get(format!("{}/api/close/state?session={sid}", app.base))
            .bearer_auth(&app.token)
            .send()?;
        let state_code = state_resp.status();
        let state: serde_json::Value = state_resp.json().unwrap_or(serde_json::Value::Null);
        if !state_code.is_success() || state.get("ok").and_then(|v| v.as_bool()) == Some(false) {
            anyhow::bail!(
                "could not read the Close item (HTTP {}): {}",
                state_code.as_u16(),
                state
                    .get("message")
                    .or_else(|| state.get("error"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("no detail")
            );
        }
        if json {
            println!("{}", serde_json::to_string_pretty(&state)?);
            return Ok(());
        }
        match state.get("item") {
            Some(serde_json::Value::Null) | None => {
                println!("Close session {sid} — no item yet");
            }
            Some(item) => {
                println!(
                    "Close session {sid}\nstatus: {}  goal: {}",
                    item.get("status").and_then(|v| v.as_str()).unwrap_or("?"),
                    item.get("goal").and_then(|v| v.as_str()).unwrap_or("")
                );
                if let Some(tasks) = item.get("tasks").and_then(|v| v.as_array()) {
                    for t in tasks {
                        println!(
                            "  [{}] {}  {}",
                            t.get("status").and_then(|v| v.as_str()).unwrap_or("?"),
                            t.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                            t.get("session_id").and_then(|v| v.as_str()).unwrap_or("")
                        );
                        // Same result the rail shows under a task row.
                        if let Some(result) = t
                            .get("result")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|r| !r.is_empty())
                        {
                            for line in result.lines() {
                                println!("      {line}");
                            }
                        }
                    }
                }
                if let Some(brief) = item.get("brief").and_then(|v| v.as_str()) {
                    if !brief.trim().is_empty() {
                        println!("\nbrief:\n{brief}");
                    }
                }
            }
        }
        return Ok(());
    }

    let Some(goal) = goal.map(str::trim).filter(|g| !g.is_empty()) else {
        println!("{sid}");
        return Ok(());
    };

    let sent: serde_json::Value = app
        .client
        .post(format!("{}/api/chat", app.base))
        .bearer_auth(&app.token)
        .json(&serde_json::json!({ "input": goal, "mode": "do", "session_id": sid }))
        .send()?
        .json()?;
    if sent.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        anyhow::bail!(
            "the app refused the turn: {}",
            sent.get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("no detail")
        );
    }
    if !wait {
        println!("{sid}");
        return Ok(());
    }
    // Wait for THIS session to leave the running set, then print its last answer.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(900);
    loop {
        if std::time::Instant::now() > deadline {
            anyhow::bail!("timed out waiting for the Close turn");
        }
        let running: serde_json::Value = app
            .client
            .get(format!("{}/api/sessions/running", app.base))
            .bearer_auth(&app.token)
            .send()?
            .json()?;
        let active = running
            .get("running")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().any(|v| v.as_str() == Some(sid.as_str())))
            .unwrap_or(false);
        if !active {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    let history: serde_json::Value = app
        .client
        .get(format!("{}/api/history?session={sid}&limit=8", app.base))
        .bearer_auth(&app.token)
        .send()?
        .json()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&history)?);
        return Ok(());
    }
    if let Some(arr) = history.as_array() {
        if let Some(last) = arr.iter().rev().find(|e| {
            e.get("role").and_then(|v| v.as_str()) == Some("assistant")
                && e.get("content")
                    .and_then(|v| v.as_str())
                    .map(|c| !c.trim().is_empty())
                    .unwrap_or(false)
        }) {
            println!(
                "{}",
                last.get("content").and_then(|v| v.as_str()).unwrap_or("")
            );
            return Ok(());
        }
    }
    println!("{sid}");
    Ok(())
}

/// v5.0.0: GUI-free `close close`. Opens or creates the Close conversation in
/// the shared store (same rules as the app's POST /api/close/session), then
/// runs the goal turn through the local headless runtime. Dispatched tasks,
/// their review and the completion summary all run in this process; `--wait`
/// prints the final answer once they settle. No HTTP/GUI process is started.
fn cmd_close_local(
    goal: Option<&str>,
    fresh: bool,
    status: bool,
    wait: bool,
    json: bool,
) -> anyhow::Result<()> {
    let db = close_gui::db::Db::open()?;
    let sid = close_cli::close_local::open_close_session(&db, fresh)?;
    if status {
        let detail = match close_gui::items::item_for_session(&db, &sid)? {
            Some(item) => close_gui::items::get_item(&db, &item.id)?,
            None => None,
        };
        let state = serde_json::json!({
            "ok": true,
            "close": true,
            "item": detail,
        });
        if json {
            println!("{}", serde_json::to_string_pretty(&state)?);
            return Ok(());
        }
        match state.get("item") {
            Some(serde_json::Value::Null) | None => {
                println!("Close session {sid} — no item yet");
            }
            Some(item) => {
                println!(
                    "Close session {sid}\nstatus: {}  goal: {}",
                    item.get("status").and_then(|v| v.as_str()).unwrap_or("?"),
                    item.get("goal").and_then(|v| v.as_str()).unwrap_or("")
                );
                if let Some(tasks) = item.get("tasks").and_then(|v| v.as_array()) {
                    for t in tasks {
                        println!(
                            "  [{}] {}  {}",
                            t.get("status").and_then(|v| v.as_str()).unwrap_or("?"),
                            t.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                            t.get("session_id").and_then(|v| v.as_str()).unwrap_or("")
                        );
                        if let Some(result) = t
                            .get("result")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|r| !r.is_empty())
                        {
                            for line in result.lines() {
                                println!("      {line}");
                            }
                        }
                    }
                }
                if let Some(brief) = item.get("brief").and_then(|v| v.as_str()) {
                    if !brief.trim().is_empty() {
                        println!("\nbrief:\n{brief}");
                    }
                }
            }
        }
        return Ok(());
    }
    let Some(goal) = goal.map(str::trim).filter(|g| !g.is_empty()) else {
        println!("{sid}");
        return Ok(());
    };
    let result = close_cli::close_local::run_close_goal(&sid, goal)?;
    // Local mode is self-contained: wait for dispatched tasks, review and the
    // summary turn before this process exits (background threads die with it).
    close_cli::close_local::wait_all();
    if !wait {
        println!("{sid}");
        return Ok(());
    }
    if json {
        let rows = db.list_messages(&sid)?;
        let tail: Vec<_> = rows
            .into_iter()
            .rev()
            .take(8)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        println!("{}", serde_json::to_string_pretty(&tail)?);
        return Ok(());
    }
    if let Some(answer) = close_cli::close_local::last_assistant_message(&db, &sid) {
        println!("{answer}");
    } else if !result.answer.trim().is_empty() {
        println!("{}", result.answer);
    } else {
        println!("{sid}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// v1.4.0 Close — `close item`
// ---------------------------------------------------------------------------

/// Resolve an id or a unique prefix (8 chars is what `list` prints).
pub(super) fn resolve_item_id(prefix: &str) -> anyhow::Result<String> {
    let db = close_gui::db::Db::open()?;
    let all = close_gui::items::list_items(&db)?;
    if all.iter().any(|i| i.item.id == prefix) {
        return Ok(prefix.to_string());
    }
    let matches: Vec<String> = all
        .into_iter()
        .map(|i| i.item.id)
        .filter(|id| id.starts_with(prefix))
        .collect();
    match matches.len() {
        1 => Ok(matches[0].clone()),
        0 => anyhow::bail!("no item matches {prefix:?}"),
        _ => anyhow::bail!(
            "{prefix:?} matches {} items; pass the full id",
            matches.len()
        ),
    }
}

pub(super) fn cmd_item_list(json: bool) -> anyhow::Result<()> {
    let db = close_gui::db::Db::open()?;
    let items = close_gui::items::list_items(&db)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&items)?);
        return Ok(());
    }
    if items.is_empty() {
        println!("no items — create one with: close item new --title \"...\" --goal \"...\"");
        return Ok(());
    }
    for it in items {
        let short: String = it.item.id.chars().take(8).collect();
        println!(
            "{short}  {:<11}  {}/{}  {}",
            it.item.status, it.tasks_done, it.tasks_total, it.item.title
        );
    }
    Ok(())
}

pub(super) fn cmd_item_show(id: &str, json: bool) -> anyhow::Result<()> {
    let full = resolve_item_id(id)?;
    let db = close_gui::db::Db::open()?;
    let detail = close_gui::items::get_item(&db, &full)?
        .ok_or_else(|| anyhow::anyhow!("item not found: {full}"))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&detail)?);
        return Ok(());
    }
    println!("{}  [{}]", detail.item.title, detail.item.status);
    if !detail.item.cwd.is_empty() {
        println!("cwd:  {}", detail.item.cwd);
    }
    println!(
        "goal: {}",
        if detail.item.goal.trim().is_empty() {
            "—"
        } else {
            &detail.item.goal
        }
    );
    if detail.tasks.is_empty() {
        println!("tasks: none");
    } else {
        println!("tasks:");
        for t in &detail.tasks {
            println!("  {:<10} {}  ({})", t.status, t.title, t.session_id);
            if !t.result.trim().is_empty() {
                for line in t.result.trim().lines() {
                    println!("      {line}");
                }
            }
        }
    }
    println!("brief:");
    if detail.item.brief.trim().is_empty() {
        println!("  (empty)");
    } else {
        println!("{}", detail.item.brief);
    }
    Ok(())
}

pub(super) fn cmd_item_new(title: &str, goal: &str, cwd: &str) -> anyhow::Result<()> {
    let db = close_gui::db::Db::open()?;
    let item = close_gui::items::create_item(&db, title, goal, cwd)?;
    println!("{}", item.id);
    Ok(())
}

pub(super) fn cmd_item_dispatch(
    id: &str,
    title: &str,
    prompt: &str,
    wait: bool,
) -> anyhow::Result<()> {
    let full = resolve_item_id(id)?;
    // GUI path when the desktop app is live: dispatch over its HTTP API.
    if let Some(h) = runtime_handle() {
        let port = h.get("port").and_then(|v| v.as_u64()).unwrap_or(0);
        let token = h.get("token").and_then(|v| v.as_str()).unwrap_or("");
        if port != 0 && !token.is_empty() {
            // 127.0.0.1 must bypass a system proxy (see close_core::net).
            let client = reqwest::blocking::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(10))
                .build()?;
            let base_url = format!("http://127.0.0.1:{port}");
            let alive = client
                .get(format!("{base_url}/api/state"))
                .bearer_auth(token)
                .timeout(std::time::Duration::from_secs(3))
                .send()
                .map(|r| r.status().is_success())
                .unwrap_or(false);
            if alive {
                let resp = client
                    .post(format!("{base_url}/api/items/{full}/dispatch"))
                    .bearer_auth(token)
                    .json(&serde_json::json!({ "title": title, "prompt": prompt }))
                    .send()
                    .map_err(|e| anyhow::anyhow!("cannot reach the running app at {base_url}: {e}"))?;
                let status = resp.status();
                let body: serde_json::Value = resp.json().unwrap_or_else(|_| serde_json::json!({}));
                if !status.is_success()
                    || body.get("ok").and_then(|v| v.as_bool()) != Some(true)
                {
                    anyhow::bail!(
                        "dispatch failed (HTTP {}): {}",
                        status.as_u16(),
                        body.get("message")
                            .or_else(|| body.get("error"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("no detail")
                    );
                }
                println!(
                    "{}",
                    body.get("session_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                );
                return Ok(());
            }
        }
    }
    // v5.0.0: no live GUI runtime (missing or stale runtime.json) — run the
    // task locally from the CLI process. --wait blocks until it settles;
    // without it a detached worker process keeps running after we return.
    cmd_item_dispatch_local(&full, title, prompt, wait)
}

fn cmd_item_dispatch_local(
    full: &str,
    title: &str,
    instructions: &str,
    wait: bool,
) -> anyhow::Result<()> {
    let title = title.trim();
    if title.is_empty() {
        anyhow::bail!("a task needs a title");
    }
    let db = close_gui::db::Db::open()?;
    let detail = close_gui::items::get_item(&db, full)?
        .ok_or_else(|| anyhow::anyhow!("item not found: {full}"))?;
    let session_id = uuid::Uuid::new_v4().to_string();
    let ts = close_gui::now_iso();
    let session_title: String = format!("[Close] {title}").chars().take(80).collect();
    db.create_session_kind(&session_id, &session_title, &ts, "close_task")?;
    let task_prompt = close_gui::close_ops::item_task_prompt(
        &detail.item.title,
        &detail.item.goal,
        title,
        "",
        instructions,
        &detail.item.cwd,
    );
    if let Err(e) =
        close_gui::items::dispatch_task(&db, full, &session_id, title, &task_prompt)
    {
        let _ = db.delete_session(&session_id);
        return Err(anyhow::anyhow!("failed to record the task: {e}"));
    }
    if wait {
        let _ = close_cli::close_local::ensure_installed();
        close_cli::close_local::dispatch_local_task(close_gui::close_ops::LocalTaskRequest {
            item_id: full.to_string(),
            session_id: session_id.clone(),
            title: title.to_string(),
            goal: detail.item.goal.clone(),
            note: String::new(),
            instructions: instructions.to_string(),
            cwd: detail.item.cwd.clone(),
            prompt: task_prompt,
        })?;
        close_cli::close_local::wait_all();
        println!("{session_id}");
        if let Ok(Some(task)) = close_gui::items::task_for_session(&db, &session_id) {
            println!("status: {}", task.status);
            if !task.result.trim().is_empty() {
                println!("{}", task.result);
            }
        }
        return Ok(());
    }
    close_cli::close_local::spawn_detached_task(
        &session_id,
        title,
        &task_prompt,
        &detail.item.cwd,
    )?;
    println!("{session_id}");
    Ok(())
}

/// v3.0.6: `close update sign latest.json` — publish a release the updater
/// will actually install.
///
/// The signature covers `blake3(canonical document)`: the manifest serialized
/// without its `signature` field, exactly what `Manifest::verify` recomputes.
/// Signing the FILE would not do — a pretty-printed file is not the canonical
/// form — so the document is parsed and re-serialized here.
///
/// The key is the same one `close plugins keygen` creates; the private key
/// never leaves this machine and never enters the repository.
/// Write `body` to `path` atomically: a temp file in the same directory, then a
/// rename. A crash or a full disk mid-write used to leave a truncated manifest
/// (or config) behind, which then failed to parse on the next run (CLI-021).
pub(super) fn write_atomic(path: &str, body: &[u8]) -> anyhow::Result<()> {
    let target = std::path::Path::new(path);
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    std::fs::write(&tmp, body).map_err(|e| anyhow::anyhow!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::anyhow!("replace {path}: {e}")
    })?;
    Ok(())
}

pub(super) fn cmd_update_sign(path: &str) -> anyhow::Result<()> {
    use close_core::update::Manifest;
    let bytes = std::fs::read(path).map_err(|e| anyhow::anyhow!("read {path}: {e}"))?;
    let manifest = Manifest::parse(&bytes)
        .map_err(|e| anyhow::anyhow!("{path} is not a valid release manifest: {e}"))?;
    let signature = close_plugins::sign::sign_bytes(&manifest.canonical())?;
    // Patch the FILE, not a typed round-trip: deserializing into `Manifest` and
    // serializing it back dropped every field this build does not know about,
    // so signing a manifest from a newer producer quietly deleted its extra
    // keys (CLI-021). Only `signature` changes here.
    let mut document: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| anyhow::anyhow!("{path} is not valid JSON: {e}"))?;
    let object = document
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{path} must contain a JSON object"))?;
    object.insert(
        "signature".to_string(),
        serde_json::Value::String(signature.clone()),
    );
    // Pretty JSON: this file is published, reviewed and pasted into bug reports.
    let body = serde_json::to_string_pretty(&document)?;
    write_atomic(path, format!("{body}\n").as_bytes())?;

    let public =
        std::fs::read_to_string(close_plugins::sign::public_key_path()).unwrap_or_default();
    println!("signed {path}");
    println!("  signature : {signature}");
    if !public.trim().is_empty() {
        println!("  public key: {}", public.trim());
        println!(
            "  trust it  : close settings set update-pubkey {}",
            public.trim()
        );
    } else {
        println!(
            "  public key: (not found at {})",
            close_plugins::sign::public_key_path().display()
        );
    }
    Ok(())
}

/// v1.3.5: `close update check` — the same manifest/semver/hash policy the app
/// uses, as a one-shot. Read-only: it never downloads or installs anything.
pub(super) fn cmd_update_check(json: bool) -> anyhow::Result<()> {
    let st = style::Style::detect();
    // A broken config must not silently read as "updates are not configured":
    // say what happened, then continue with the defaults so --json stays valid.
    let cfg = match close_core::config::Config::load_user_config() {
        Ok(c) => c.update,
        Err(e) => {
            eprintln!("warning: could not load the config ({e}); [update] settings ignored");
            Default::default()
        }
    };
    let client = close_core::update::UpdateClient::new(cfg.clone(), close_core::CORE_VERSION);
    let paths = close_core::update::UpdatePaths::global();
    let (outcome, avail) = client.check(&paths)?;
    if json {
        let platforms: Vec<serde_json::Value> = avail
            .as_ref()
            .map(|a| {
                a.manifests
                    .iter()
                    .map(|(k, asset)| {
                        serde_json::json!({
                            "key": k,
                            "current": k == close_core::update::platform_key(),
                            "size": asset.size,
                            "sha256": asset.sha256,
                            "kind": asset.kind,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "current": close_core::CORE_VERSION,
                "platform": close_core::update::platform_key(),
                "state": match outcome {
                    close_core::update::CheckOutcome::NotConfigured => "not-configured",
                    close_core::update::CheckOutcome::UpToDate => "up-to-date",
                    close_core::update::CheckOutcome::NoManifest => "no-manifest",
                    close_core::update::CheckOutcome::Available => "available",
                },
                "version": avail.as_ref().map(|a| a.version.clone()),
                "notes_url": avail.as_ref().map(|a| a.notes_url.clone()).unwrap_or_default(),
                "blocked": avail.as_ref().map(|a| a.blocked).unwrap_or(false),
                "manual_url": cfg.manual_url(),
                "platforms": platforms,
            }))?
        );
        return Ok(());
    }
    println!(
        "{}",
        st.head(
            "update",
            &format!(
                "v{} · {}",
                close_core::CORE_VERSION,
                close_core::update::platform_key()
            )
        )
    );
    match outcome {
        close_core::update::CheckOutcome::NotConfigured => {
            println!(
                "{}",
                st.note(&format!(
                    "no update source is configured; run close settings set update-source {} (or add [update] repo = \"{}\" to config.toml)",
                    close_core::update::DEFAULT_UPDATE_REPO,
                    close_core::update::DEFAULT_UPDATE_REPO
                ))
            );
        }
        close_core::update::CheckOutcome::UpToDate => {
            println!("{}", st.note("this is the newest release"));
        }
        close_core::update::CheckOutcome::NoManifest => {
            println!("{}", st.note("the newest release carries no latest.json (or none for this platform); ignored"));
        }
        close_core::update::CheckOutcome::Available => {
            let a = avail
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("available without a payload"))?;
            println!("{}", st.note(&format!("update available: v{}", a.version)));
            // v5.0.0: exact platform → OS family → generic entry; mark the one
            // that actually serves this machine, not only an exact key match.
            let resolved = a.asset_for_current().map(|(k, _)| k.to_string());
            for (key, asset) in &a.manifests {
                println!(
                    "  {:<16} {:>10}  {}  {}",
                    key,
                    asset.size,
                    asset.sha256_prefix(),
                    asset.kind
                );
                if key == close_core::update::platform_key() || resolved.as_deref() == Some(key.as_str()) {
                    println!("  {}", st.note("(this machine)"));
                }
            }
            if a.blocked {
                println!("{}", st.note("this version is blocked after repeated failed installs; install it manually"));
            }
            if !a.notes_url.is_empty() {
                println!("  {}", a.notes_url);
            }
            println!(
                "{}",
                st.note("run `close update install` — the running app performs the swap")
            );
        }
    }
    Ok(())
}

/// v1.3.5: `close update install` — drive the RUNNING app (it owns the install
/// path and the pid the helper waits for). A CLI invoked from a shell is not the
/// process being replaced, so it must not plan the swap itself.
pub(super) fn cmd_update_install(platform: Option<&str>) -> anyhow::Result<()> {
    let st = style::Style::detect();
    let h = runtime_handle().ok_or_else(|| {
        anyhow::anyhow!(
            "Close Agent is not running. The swap is performed by the app itself; open it and use the update chip (or install the package manually)."
        )
    })?;
    let port = h.get("port").and_then(|v| v.as_u64()).unwrap_or(0);
    let token = h
        .get("token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if port == 0 || token.is_empty() {
        anyhow::bail!("runtime.json is incomplete; restart the app");
    }
    let base = format!("http://127.0.0.1:{port}");
    // 127.0.0.1 must bypass a system proxy (see close_core::net).
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let auth = |r: reqwest::blocking::RequestBuilder| r.bearer_auth(&token);

    // 1. ask the app what it sees (it reads the same config the GUI does).
    let status: serde_json::Value = auth(client.get(format!("{base}/api/update/status")))
        .send()?
        .error_for_status()?
        .json()?;
    let version = status
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if version.is_empty() {
        let checked: serde_json::Value = auth(client.post(format!("{base}/api/update/check")))
            .send()?
            .error_for_status()?
            .json()?;
        if checked
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .is_empty()
        {
            println!("{}", st.note("no update is available right now"));
            return Ok(());
        }
    }
    let key = platform.map(|s| s.to_string()).unwrap_or_else(|| {
        status
            .get("platform")
            .and_then(|v| v.as_str())
            .unwrap_or(close_core::update::platform_key())
            .to_string()
    });
    if status
        .get("blocked")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        anyhow::bail!(
            "this version is blocked after repeated failed installs; download it manually: {}",
            status
                .get("manual_url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
        );
    }
    println!("{}", st.head("update", &format!("installing for {key}")));

    // 2. download + verify + stage inside the app.
    auth(client.post(format!("{base}/api/update/download")))
        .json(&serde_json::json!({ "platform": key }))
        .send()?
        .error_for_status()?;
    let started = std::time::Instant::now();
    let deadline = started + std::time::Duration::from_secs(3600);
    let mut seen_busy = false;
    loop {
        if std::time::Instant::now() > deadline {
            anyhow::bail!("the download did not finish within an hour; see the app log");
        }
        std::thread::sleep(std::time::Duration::from_millis(700));
        let s: serde_json::Value = auth(client.get(format!("{base}/api/update/status")))
            .send()?
            .error_for_status()?
            .json()?;
        let state = s.get("state").and_then(|v| v.as_str()).unwrap_or("");
        let reported_error = s.get("error").and_then(|v| v.as_str()).unwrap_or("");
        if state == "rolled-back" {
            println!();
            anyhow::bail!(
                "the update rolled back; the previous version is running again. Manual download: {}",
                s.get("manual_url").and_then(|v| v.as_str()).unwrap_or("")
            );
        }
        if matches!(state, "downloading" | "verifying" | "staging") {
            seen_busy = true;
            let done = s
                .pointer("/progress/done")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let total = s
                .pointer("/progress/total")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let pct = if total > 0 { done * 100 / total } else { 0 };
            print!("\r  {state:<12} {pct:>3}%  {} / {} bytes", done, total);
            use std::io::Write;
            let _ = std::io::stdout().flush();
        }
        match update_poll_decision(state, reported_error, seen_busy, started.elapsed()) {
            UpdatePoll::Wait => {}
            UpdatePoll::Installing => {
                println!();
                break;
            }
            UpdatePoll::Failed(msg) => {
                println!();
                anyhow::bail!("{msg}");
            }
        }
    }

    // 3. hand over to the helper; the app exits right after answering.
    let resp = auth(client.post(format!("{base}/api/update/install"))).send()?;
    if !resp.status().is_success() {
        let body: serde_json::Value = resp.json().unwrap_or_default();
        anyhow::bail!(
            "the app refused to install: {}",
            body.get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error")
        );
    }
    println!(
        "{}",
        st.note("Close Agent is restarting into the new version")
    );
    Ok(())
}

pub(super) fn update_poll_decision(
    state: &str,
    error: &str,
    seen_busy: bool,
    elapsed: std::time::Duration,
) -> UpdatePoll {
    match state {
        "downloading" | "verifying" | "staging" => UpdatePoll::Wait,
        "installing" => UpdatePoll::Installing,
        _ => {
            if !error.is_empty() {
                UpdatePoll::Failed(format!("the update failed: {error}"))
            } else if seen_busy {
                UpdatePoll::Failed(format!(
                    "the update stopped unexpectedly: the app reports state `{state}` with no error (see the app log)"
                ))
            } else if elapsed >= UPDATE_POLL_START_GRACE {
                UpdatePoll::Failed(format!(
                    "the app did not start the update: it reports state `{state}` with no error (see the app log)"
                ))
            } else {
                UpdatePoll::Wait
            }
        }
    }
}

/// v1.3.0: attach = talk to the app that is already running.
///
/// This is the first half of "one runtime": a second process can SEE the live
/// app (pid, port, version) and its running sessions instead of opening the
/// SQLite file and guessing. Mutating commands still go through the database
/// today; the HTTP route is additive, never a replacement.
pub(super) fn cmd_attach(ps: bool, json: bool) -> anyhow::Result<()> {
    let st = style::Style::detect();
    let h = runtime_handle().ok_or_else(|| {
        anyhow::anyhow!("no running Close Agent (no runtime.json); start the app first")
    })?;
    let port = h.get("port").and_then(|v| v.as_u64()).unwrap_or(0);
    let token = h.get("token").and_then(|v| v.as_str()).unwrap_or("");
    let pid = h.get("pid").and_then(|v| v.as_u64()).unwrap_or(0);
    let version = h.get("version").and_then(|v| v.as_str()).unwrap_or("?");
    if port == 0 || token.is_empty() {
        anyhow::bail!("runtime.json is incomplete; restart the app");
    }
    // Liveness: a stale file from a crashed process must not look attached.
    // v1.3.4: this used `kill -0`, which is Unix-only. The port answered or it
    // did not — that is the portable truth, and it also proves the token works.
    // 127.0.0.1 must bypass a system proxy (see close_core::net).
    let probe = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(3))
        .build()?;
    let alive = probe
        .get(format!("http://127.0.0.1:{port}/api/state"))
        .bearer_auth(token)
        .send()
        .map(|r| r.status().is_success())
        .unwrap_or(false);
    if !alive {
        anyhow::bail!(
            "runtime.json points at port {port} (pid {pid}), which is not answering (stale file)"
        );
    }
    if !ps {
        if json {
            println!("{}", serde_json::to_string_pretty(&h)?);
        } else {
            println!(
                "{}",
                st.head("attach", &format!("pid {pid} · port {port} · v{version}"))
            );
            println!(
                "{}",
                st.note(&format!(
                    "http://127.0.0.1:{port} · token in {}",
                    close_core::paths::data_root()
                        .join("runtime.json")
                        .display()
                ))
            );
        }
        return Ok(());
    }
    // 127.0.0.1 must bypass a system proxy (see close_core::net).
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()?;
    let url = format!("http://127.0.0.1:{port}/api/sessions/running");
    let resp = client.get(url).bearer_auth(token).send()?;
    let body: serde_json::Value = resp.json()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&body)?);
        return Ok(());
    }
    // The server answers {"running": [session ids]} (session_kernel::running_snapshot).
    let ids = body
        .get("running")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    println!(
        "{}",
        st.head("attach ps", &format!("{} running session(s)", ids.len()))
    );
    for id in ids {
        if let Some(s) = id.as_str() {
            println!("  {s}");
        }
    }
    if body.get("sessions").is_none() {
        println!("{}", st.note(&body.to_string()));
    }
    Ok(())
}

pub(super) fn cmd_advisor(action: AdvisorAction) -> anyhow::Result<()> {
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let st = style::Style::detect();
    let adv = cfg.advisor.clone();
    let active = cfg
        .model
        .as_ref()
        .and_then(|m| m.active_profile.clone())
        .unwrap_or_default();
    match action {
        AdvisorAction::Use { profile } => return cmd_advisor_use(profile.as_deref()),
        AdvisorAction::Off => {
            let mut cfg = parity::config_for_write()?;
            cfg.advisor.enabled = false;
            save_advisor(&cfg)?;
            println!("{}", st.note("advisor off (profile kept)"));
            return Ok(());
        }
        AdvisorAction::On => {
            let mut cfg = parity::config_for_write()?;
            if cfg.advisor.profile.trim().is_empty() {
                anyhow::bail!("no advisor profile stored; run `close advisor use`");
            }
            cfg.advisor.enabled = true;
            save_advisor(&cfg)?;
            println!("{}", st.note("advisor on"));
            return Ok(());
        }
        AdvisorAction::Status => {
            println!(
                "{}",
                st.head("advisor", if adv.is_usable() { "enabled" } else { "off" })
            );
            println!("  enabled   {}", adv.enabled);
            println!(
                "  profile   {}",
                if adv.profile.is_empty() {
                    "-"
                } else {
                    &adv.profile
                }
            );
            println!("  mode      {}", adv.mode.as_str());
            println!("  budget    {} / turn", adv.budget());
            println!("  interval  {} steps", adv.interval());
            match cfg.profiles.iter().find(|p| p.name == adv.profile) {
                Some(p) => {
                    println!("  model     {} ({})", p.model, p.base_url);
                    if !active.is_empty() && active == adv.profile {
                        println!("  {}", st.status(style::SYM_ERR, style::Color::Err, "the advisor profile IS the worker profile — that is not a second model"));
                    }
                }
                None if adv.profile.is_empty() => {}
                None => println!(
                    "  {}",
                    st.status(
                        style::SYM_ERR,
                        style::Color::Err,
                        "that profile does not exist; add a [[profiles]] entry with this name"
                    )
                ),
            }
            if !adv.is_usable() {
                println!();
                print!("{}", st.note("hint: set [advisor] enabled = true, profile = \"advisor\" in config.toml, then add that [[profiles]] entry"));
            }
            Ok(())
        }
        AdvisorAction::Ask { question } => {
            if !adv.is_usable() {
                anyhow::bail!("advisor is not enabled/configured; run `close advisor status`");
            }
            let p = cfg
                .profiles
                .iter()
                .find(|p| p.name == adv.profile)
                .ok_or_else(|| anyhow::anyhow!("no [[profiles]] entry named {:?}", adv.profile))?;
            let provider = close_core::providers::build_provider_with(
                Some(&cfg),
                p,
                adv.profile.clone(),
                cfg.tools.timeout_secs.max(60) as u64,
                2,
                None,
                false,
                "",
            )?;
            let advisor = close_core::advisor::Advisor::new(
                std::sync::Arc::from(provider),
                p.model.clone(),
                adv.clone(),
            );
            let brief =
                format!("TASK: a manual check from the terminal.\n\nUSER QUESTION: {question}");
            match advisor.consult(
                &brief,
                &question,
                close_core::advisor::AdvisorTrigger::OnDemand,
            ) {
                Some(a) => {
                    println!(
                        "{}",
                        st.head(
                            "advisor",
                            &format!("{} · {} · {}ms", a.model, a.verdict.as_str(), a.latency_ms)
                        )
                    );
                    println!("{}", a.text.trim());
                    Ok(())
                }
                None => anyhow::bail!(
                    "advisor did not answer: {}",
                    advisor
                        .last_error()
                        .unwrap_or_else(|| "unknown".to_string())
                ),
            }
        }
    }
}

pub(super) fn cmd_skill(action: SkillAction) -> anyhow::Result<()> {
    let st = style::Style::detect();
    let cwd = std::env::current_dir()?;
    let idx = close_core::skill_pack::SkillIndex::load(&cwd);
    match action {
        SkillAction::List => {
            println!("{}", st.head("skills", &format!("{} packs", idx.len())));
            if idx.is_empty() {
                print!(
                    "{}",
                    st.note(&format!(
                        "install one: {}//<name>/SKILL.md",
                        close_core::paths::config_root().join("skills").display()
                    ))
                );
            }
            for p in idx.packs() {
                println!("  {} — {}", p.name, p.description);
                // v4.1.0: show routing metadata so the user can see WHY a skill
                // would be picked (and what to add to make one match).
                if !p.when_to_use.trim().is_empty() {
                    println!("      use when: {}", p.when_to_use.trim());
                }
                if !p.triggers.is_empty() {
                    println!("      triggers: {}", p.triggers.join(", "));
                }
                if !p.tags.is_empty() {
                    println!("      tags: {}", p.tags.join(", "));
                }
            }
            let route = close_core::config::Config::load_auto().skills;
            println!("{}", st.note(&format!(
                "auto-routing: mode={} threshold={:.1} (set [skills] in config.toml)",
                route.mode,
                route.threshold
            )));
            for (dir, why) in &idx.rejected {
                println!(
                    "  {} {}  ({})",
                    st.paint(style::Color::Err, "!"),
                    dir.display(),
                    why
                );
            }
            Ok(())
        }
        SkillAction::Show { name } => match (idx.get(&name), idx.load_body(&name)) {
            (Some(p), Some(body)) => {
                // v4.1.0: routing metadata first (full values, including any
                // Chinese triggers), then the exact body the model gets.
                println!("skill: {}", p.name);
                if !p.when_to_use.trim().is_empty() {
                    println!("use when: {}", p.when_to_use.trim());
                }
                if !p.triggers.is_empty() {
                    println!("triggers: {}", p.triggers.join(", "));
                }
                if !p.tags.is_empty() {
                    println!("tags: {}", p.tags.join(", "));
                }
                println!();
                println!("{body}");
                Ok(())
            }
            _ => anyhow::bail!("no skill pack named {name:?}"),
        },
        SkillAction::Match { text } => {
            let query = text.join(" ");
            let cfg = close_core::config::Config::load_auto().skills;
            let hits = close_core::skill_route::rank_skills(&query, &idx, &cfg);
            println!("{}", st.head("skill match", &format!("{} hit(s)", hits.len())));
            if hits.is_empty() {
                println!("{}", st.note("no installed skill matches (nothing would be injected)"));
            }
            for h in &hits {
                let p = idx.get(&h.name);
                let desc = p.map(|p| p.description.as_str()).unwrap_or("");
                println!("  {}  score {:.2}  [{}]  — {}", h.name, h.score, h.reasons.join(", "), desc);
            }
            Ok(())
        }
        SkillAction::Validate { dir } => {
            let root = dir.map(std::path::PathBuf::from).unwrap_or(cwd);
            let mut checked = 0;
            let mut failed = 0;
            let mut skipped = 0;
            let one = root.join("SKILL.md");
            if one.is_file() {
                match std::fs::read_to_string(&one)
                    .map_err(|e| e.to_string())
                    .and_then(|raw| close_core::skill_pack::parse_skill(&raw, &root))
                {
                    Ok(p) => {
                        checked += 1;
                        println!("ok    {}  ({})", p.name, root.display());
                    }
                    Err(e) => {
                        failed += 1;
                        println!("fail  {}  ({e})", root.display());
                    }
                }
            } else {
                let mut entries: Vec<_> = std::fs::read_dir(&root)
                    .map_err(|e| anyhow::anyhow!("{}: {e}", root.display()))?
                    .filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                entries.sort();
                for d in entries {
                    // Hidden directories (.git, .cache, ...) are metadata, not
                    // candidate skill packs: ignore them silently.
                    let hidden = d
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.starts_with('.'))
                        .unwrap_or(false);
                    if hidden {
                        continue;
                    }
                    let f = d.join("SKILL.md");
                    if !f.is_file() {
                        // Report the candidate instead of skipping it in
                        // silence, but count it apart from failures: an
                        // unrelated directory next to a valid pack is noise,
                        // not a broken skill.
                        skipped += 1;
                        println!("skip  {}  (no SKILL.md)", d.display());
                        continue;
                    }
                    match std::fs::read_to_string(&f)
                        .map_err(|e| e.to_string())
                        .and_then(|raw| close_core::skill_pack::parse_skill(&raw, &d))
                    {
                        Ok(p) => {
                            checked += 1;
                            println!("ok    {}  ({})", p.name, d.display());
                        }
                        Err(e) => {
                            failed += 1;
                            println!("fail  {}  ({e})", d.display());
                        }
                    }
                }
            }
            println!(
                "{}",
                st.note(&format!("{checked} ok, {failed} failed, {skipped} skipped"))
            );
            // "0 ok, 0 failed" used to exit 0: an empty directory, or one with
            // no SKILL.md anywhere, is not a successful validation.
            if checked == 0 && failed == 0 {
                anyhow::bail!(
                    "no skill packs found in {} (expected SKILL.md or <name>/SKILL.md)",
                    root.display()
                );
            }
            if failed > 0 {
                anyhow::bail!("{failed} skill pack(s) invalid");
            }
            Ok(())
        }
    }
}

pub(super) fn cmd_memory(action: MemoryAction) -> anyhow::Result<()> {
    let store = close_core::memory_store::shared_store()
        .map_err(|e| anyhow::anyhow!("memory store unavailable: {e}"))?;
    match action {
        MemoryAction::List { scope, limit, json } => {
            let entries = store.list_in(scope.as_deref(), limit);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!({ "ok": true, "entries": entries })
                    )?
                );
            } else if entries.is_empty() {
                println!("(no memories)");
            } else {
                for e in &entries {
                    println!("{}", close_core::memory_tools::format_entry(e));
                }
            }
            Ok(())
        }
        MemoryAction::Add {
            text,
            id,
            scope,
            tags,
            json,
        } => {
            let project = std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let scope = close_core::memory_tools::resolve_scope(scope.as_deref(), "", &project)
                .map_err(anyhow::Error::msg)?;
            let id = id
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| close_core::memory_tools::derive_memory_id(&scope, &text));
            let tags: Vec<String> = tags
                .unwrap_or_default()
                .split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect();
            let mut entry =
                close_core::memory_store::MemoryEntry::new(id.clone(), scope.clone(), text);
            entry.tags = tags;
            let report = store
                .add(entry)
                .map_err(|e| anyhow::anyhow!("memory add failed: {e}"))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "id": id,
                        "scope": scope.key(),
                        "replaced": report.replaced,
                        "evicted": report.evicted,
                    }))?
                );
            } else {
                println!(
                    "Saved memory '{}' in {} ({}; {} evicted)",
                    id,
                    scope.key(),
                    if report.replaced {
                        "updated in place"
                    } else {
                        "new"
                    },
                    report.evicted_count()
                );
            }
            Ok(())
        }
        MemoryAction::Search {
            query,
            scope,
            k,
            json,
        } => {
            let hits = store.search_in(&query, scope.as_deref(), k);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!({ "ok": true, "entries": hits })
                    )?
                );
            } else if hits.is_empty() {
                println!("(no matching memories)");
            } else {
                for h in &hits {
                    let _ = store.touch(&h.id);
                    println!("{}", close_core::memory_tools::format_entry(h));
                }
            }
            Ok(())
        }
        MemoryAction::Remove { id, json } => {
            let removed = store
                .remove(&id)
                .map_err(|e| anyhow::anyhow!("memory remove failed: {e}"))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!({ "ok": true, "removed": removed })
                    )?
                );
            } else if removed {
                println!("Deleted memory '{id}'");
            } else {
                println!("No memory with id '{id}'");
            }
            Ok(())
        }
    }
}

pub(super) fn cmd_tasks(id: Option<&str>, all: bool) -> anyhow::Result<()> {
    let st = style::Style::detect();
    let ledger = close_core::task_ledger::TaskLedger::default_ledger();
    if let Some(id) = id {
        let r = ledger
            .get(id)
            .ok_or_else(|| anyhow::anyhow!("no task matches {id:?}"))?;
        println!("{}", st.head("task", &r.id));
        println!("  status   {}", r.status);
        println!("  title    {}", r.title);
        println!("  session  {}", r.session_id);
        println!("  model    {} ({})", r.model, r.provider);
        println!("  cwd      {}", r.cwd);
        println!("  steps    {} · tools {}", r.steps, r.tool_calls);
        println!("  last     {}", r.last_tool);
        if !r.summary.trim().is_empty() {
            println!("  ---");
            println!("  {}", r.summary.replace('\n', "\n  "));
        }
        return Ok(());
    }
    let rows = if all {
        ledger.list(30)
    } else {
        ledger.active()
    };
    println!(
        "{}",
        st.head(
            "tasks",
            &format!("{} {}", rows.len(), if all { "recent" } else { "running" })
        )
    );
    print!(
        "{}",
        close_core::task_ledger::render_board(&rows, close_core::task_ledger::now_ms())
    );
    Ok(())
}
