//! v3.1.2 — close-gui core P2 fixes (audit items 13-27, GUI runtime / jobs /
//! db / workspace / items / export / quota / close_ops).
//!
//! Every test drives SHIPPED public APIs only (no new test-only API), so this
//! file compiles against the 8867bb9 baseline and fails there on the bugs.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use close_core::process_registry;
use close_core::provider::{ChatRequest, ChatResponse, MockProvider, ModelProvider, ProviderRegistry};
use close_core::tool::{FnTool, ToolArgs, ToolRegistry, ToolSpec};
use close_core::tools::run_shell::RunShellTool;
use close_core::tools::spawn_agent::ProviderInherit;
use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::state::{AgentCommand, ServerState};

/// One isolated config/data root for this test binary. Config carries the
/// export test's global active profile ("current-profile") and intercept=off
/// so the bg_jobs harness can start ordinary shell jobs.
fn init_env() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("close_v312_p2_home_{pid}"));
        let data = std::env::temp_dir().join(format!("close_v312_p2_data_{pid}"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);

        let mut cfg = close_core::config::Config::default();
        cfg.providers.clear();
        cfg.profiles.clear();
        let profile: close_core::config::ModelProfile =
            serde_json::from_value(json!({ "name": "current-profile", "model": "current-model" }))
                .unwrap();
        cfg.profiles.push(profile);
        let mut model = close_core::config::ModelConfig::default();
        model.active_profile = Some("current-profile".to_string());
        cfg.model = Some(model);
        cfg.tools.intercept = "off".into();
        cfg.save(&home.join("config.toml")).unwrap();
    });
}

fn temp_db(tag: &str) -> (tempfile::TempDir, Db, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{tag}.db"));
    let db = Db::open_at(&path).unwrap();
    (dir, db, path)
}

fn state_at(path: &std::path::Path, token: &str) -> (Arc<ServerState>, tokio::sync::mpsc::UnboundedReceiver<AgentCommand>) {
    let db = Db::open_at(&path.to_path_buf()).unwrap();
    let (etx, _) = tokio::sync::broadcast::channel::<AgentEvent>(64);
    let (ctx, crx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let state = Arc::new(ServerState::new_with_db_and_token(etx, ctx, db, token.to_string()));
    (state, crx)
}

// ===========================================================================
// #24 items::recompute_item_status — reviewing is not done, planned not started
// ===========================================================================

#[test]
fn item_with_all_tasks_reviewing_is_in_progress_not_done() {
    let (_dir, db, _path) = temp_db("items_status");
    let item = close_gui::items::create_item(&db, "Ship it", "goal", "").unwrap();
    close_gui::items::dispatch_task(&db, &item.id, "s-task", "write page", "do it").unwrap();
    close_gui::items::settle_task(&db, "s-task", "completed", "done").unwrap();
    // One done task, now under review.
    close_gui::items::set_task_reviewing(&db, "s-task").unwrap();
    let status = close_gui::items::recompute_item_status(&db, &item.id).unwrap();
    assert_eq!(
        status,
        close_gui::items::ITEM_IN_PROGRESS,
        "a reviewing task is still in progress, not done"
    );
}

#[test]
fn item_with_only_planned_tasks_is_todo() {
    let (_dir, db, _path) = temp_db("items_planned");
    let item = close_gui::items::create_item(&db, "Plan", "goal", "").unwrap();
    close_gui::items::plan_tasks(
        &db,
        &item.id,
        &[("task a".to_string(), "note a".to_string())],
    )
    .unwrap();
    let status = close_gui::items::recompute_item_status(&db, &item.id).unwrap();
    assert_eq!(status, close_gui::items::ITEM_TODO, "planned tasks have not started");
}

// ===========================================================================
// #25 close_dispatch — atomic claim + cleanup on send failure
// ===========================================================================

fn close_ops_state(token: &str) -> (tempfile::TempDir, Arc<ServerState>, std::path::PathBuf, Option<tokio::sync::mpsc::UnboundedReceiver<AgentCommand>>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("close_ops.db");
    let (state, rx) = state_at(&path, token);
    (dir, state, path, Some(rx))
}

fn run_close_tool(reg: &ToolRegistry, name: &str, args: Value) -> anyhow::Result<String> {
    let tool = reg.tool(name).expect("close tool registered");
    let args: ToolArgs = args;
    tool.run(args)
}

#[test]
fn close_dispatch_send_failure_leaves_no_orphan_session_and_restores_plan() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("close_ops_fail.db");
    let db = Db::open_at(&path).unwrap();
    let (etx, _) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let (ctx, crx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    drop(crx); // runtime not accepting tasks
    let state = Arc::new(ServerState::new_with_db_and_token(etx, ctx, db, "tok".to_string()));

    let item = close_gui::items::create_item_owned(&state.db, "Goal", "goal", "", "s-close").unwrap();
    close_gui::items::plan_tasks(
        &state.db,
        &item.id,
        &[("write hero".to_string(), "note".to_string())],
    )
    .unwrap();

    let reg = ToolRegistry::new();
    close_gui::close_ops::register_tools(&reg, state.clone());
    close_gui::close_ops::set_turn_session("s-close");

    let out = run_close_tool(&reg, "close_dispatch", json!({ "task": "1" }));
    assert!(out.is_err(), "a send to a dead runtime must fail: {out:?}");

    let conn = rusqlite::Connection::open(&path).unwrap();
    let orphans: i64 = conn
        .query_row("SELECT COUNT(*) FROM sessions WHERE kind='close_task'", [], |r| r.get(0))
        .unwrap();
    let planned: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM item_tasks WHERE item_id=?1 AND status='planned'",
            rusqlite::params![item.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(orphans, 0, "failed dispatch must not leave an orphan close_task session");
    assert_eq!(planned, 1, "the planned task must be restored after a failed send");
}

#[test]
fn concurrent_close_dispatch_creates_only_one_close_task_session() {
    init_env();
    let (_dir, state, path, _rx) = close_ops_state("tok-conc");
    // keep the receiver alive
    let rx = _rx.unwrap();
    let item = close_gui::items::create_item_owned(&state.db, "Goal", "goal", "", "s-close").unwrap();
    close_gui::items::plan_tasks(
        &state.db,
        &item.id,
        &[("only task".to_string(), "note".to_string())],
    )
    .unwrap();

    let n = 8usize;
    let barrier = Arc::new(std::sync::Barrier::new(n));
    let mut handles = Vec::new();
    for _ in 0..n {
        let state = state.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let reg = ToolRegistry::new();
            close_gui::close_ops::register_tools(&reg, state.clone());
            close_gui::close_ops::set_turn_session("s-close");
            barrier.wait();
            run_close_tool(&reg, "close_dispatch", json!({ "task": "1" }))
        }));
    }
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    drop(rx);
    let ok_count = results.iter().filter(|r| r.is_ok()).count();
    let conn = rusqlite::Connection::open(&path).unwrap();
    let sessions: i64 = conn
        .query_row("SELECT COUNT(*) FROM sessions WHERE kind='close_task'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sessions, 1, "exactly one dispatcher may create a close_task session");
    assert!(ok_count >= 1, "one dispatcher must succeed");
}

// ===========================================================================
// #26 close_status — DB errors must not be swallowed as "no item detail"
// ===========================================================================

#[test]
fn close_status_propagates_db_errors_instead_of_no_item_detail() {
    init_env();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("close_status.db");
    let (state, _rx) = state_at(&path, "tok-status");
    let item = close_gui::items::create_item_owned(&state.db, "Goal", "goal", "", "s-close").unwrap();
    close_gui::items::plan_tasks(
        &state.db,
        &item.id,
        &[("task".to_string(), "note".to_string())],
    )
    .unwrap();

    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("DROP TABLE item_tasks").unwrap();
    drop(conn);

    let reg = ToolRegistry::new();
    close_gui::close_ops::register_tools(&reg, state.clone());
    close_gui::close_ops::set_turn_session("s-close");
    let out = run_close_tool(&reg, "close_status", json!({}));
    let err = out.expect_err("a DB failure in get_item must be an Err, not 'no item detail'");
    assert!(
        err.to_string().contains("close_status failed"),
        "the failure must name the tool: {err}"
    );
}

// ===========================================================================
// #27 export — per-session model, DB errors propagated, safe session id
// ===========================================================================

#[test]
fn export_uses_recorded_session_model_not_the_current_active_profile() {
    init_env();
    let (_dir, db, _path) = temp_db("export_profile");
    db.create_session("hist", "History", "2026-01-01T00:00:00Z").unwrap();
    db.record_usage(
        "2026-01-01T00:00:01Z",
        "hist",
        "old-profile",
        "old-model",
        "openai",
        10,
        2,
        1,
        10,
        20,
    )
    .unwrap();
    let b = close_gui::export::export_session(&db, "hist").unwrap();
    assert_eq!(
        b.session.profile, "old-profile",
        "an export must carry the model the session actually ran, not today's active profile"
    );

    db.create_session("fresh", "Fresh", "2026-01-02T00:00:00Z").unwrap();
    let b2 = close_gui::export::export_session(&db, "fresh").unwrap();
    assert_ne!(
        b2.session.profile, "current-profile",
        "a session with no recorded model must not be mislabelled with the active profile"
    );
    assert_eq!(b2.session.profile, "unknown");
}

#[test]
fn export_propagates_session_mode_and_gist_read_errors() {
    let (_dir, db, path) = temp_db("export_dberr");
    db.create_session("bad_mode", "T", "2026-01-01T00:00:00Z").unwrap();
    db.create_session("bad_gist", "T", "2026-01-01T00:00:00Z").unwrap();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("UPDATE sessions SET mode = X'FF' WHERE id = 'bad_mode'", [])
            .unwrap();
        conn.execute("UPDATE sessions SET gist = X'FF' WHERE id = 'bad_gist'", [])
            .unwrap();
    }
    assert!(
        close_gui::export::export_session(&db, "bad_mode").is_err(),
        "a mode read error must propagate, not default to ''"
    );
    assert!(
        close_gui::export::export_session(&db, "bad_gist").is_err(),
        "a gist read error must propagate, not default to ''"
    );
}

#[test]
fn export_rejects_a_session_id_that_is_not_a_safe_path_component() {
    let (_dir, db, _path) = temp_db("export_path");
    for bad in ["../escape", "a/b", "a\\b", "..", "."] {
        let err = close_gui::export::export_session(&db, bad)
            .expect_err("unsafe session id must be refused")
            .to_string();
        assert!(
            err.contains("invalid session id"),
            "refusal for {bad:?} must name the invalid id: {err}"
        );
    }
}

// ===========================================================================
// #21/#22 db damaged-database backup — name, WAL copy, quota cleanup
// ===========================================================================

#[test]
fn damaged_db_backup_uses_quota_name_copies_wal_and_is_counted_and_pruned() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("close.db");
    std::fs::write(&path, b"this is not a sqlite database").unwrap();
    std::fs::write(dir.path().join("close.db-wal"), b"WAL-COMMITTED-DATA").unwrap();

    let err = match Db::open_at(&path) {
        Ok(_) => panic!("a damaged database must be refused"),
        Err(e) => e.to_string(),
    };
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    let backup_name = names
        .iter()
        .find(|n| n.starts_with("close.db.corrupt-") && n.ends_with(".db"))
        .unwrap_or_else(|| panic!("no close.db.corrupt-<stamp>.db backup created: {names:?}"))
        .clone();
    assert!(
        err.contains(&backup_name),
        "the error must name the backup that was kept: {err}"
    );
    let backup_wal = dir.path().join(format!("{backup_name}-wal"));
    assert_eq!(
        std::fs::read(&backup_wal).expect("WAL sidecar must be copied with the backup"),
        b"WAL-COMMITTED-DATA"
    );

    // quota counts the backup (main + -wal) and prunes it.
    let measured = close_gui::quota::measure(dir.path());
    assert!(
        measured >= (b"this is not a sqlite database".len() + b"WAL-COMMITTED-DATA".len()) as u64,
        "quota must account for corrupt backups, measured {measured}"
    );
    // A legacy spelling must also be recognised and pruned.
    let legacy = dir.path().join("close.corrupt-1.db");
    std::fs::write(&legacy, b"legacy").unwrap();
    let limits = close_gui::quota::Limits {
        total_bytes: 1_000_000,
        journal_keep_days: 0,
        attachments_keep_days: 0,
        backups_keep: 0,
    };
    let report = close_gui::quota::enforce(dir.path(), &limits, std::time::SystemTime::now());
    let deleted: Vec<String> = report.deleted.iter().map(|d| d.path.clone()).collect();
    assert!(
        deleted.iter().any(|p| p.contains("close.db.corrupt-")),
        "the new backup must be pruned: {deleted:?}"
    );
    assert!(
        deleted.iter().any(|p| p.contains("close.corrupt-1.db")),
        "the legacy backup spelling must be pruned too: {deleted:?}"
    );
    assert!(!dir.path().join(&backup_name).exists());
}

// ===========================================================================
// #23 db truncate/clear — transaction + propagated row-read errors
// ===========================================================================

#[test]
fn truncate_and_clear_propagate_read_errors_and_roll_back() {
    let (_dir, db, path) = temp_db("db_tx");
    let ts = "2026-01-01T00:00:00Z";
    db.create_session("s1", "T", ts).unwrap();
    db.add_message("s1", "user", "first", None, ts).unwrap();
    let bad = db.add_message("s1", "assistant", "second", None, ts).unwrap();
    let cut = db.add_message("s1", "user", "third", None, ts).unwrap();
    let fts_before: i64 = {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("UPDATE messages SET content = X'FF' WHERE id = ?1", rusqlite::params![bad])
            .unwrap();
        conn.query_row("SELECT COUNT(*) FROM message_fts WHERE session_id='s1'", [], |r| r.get(0))
            .unwrap()
    };
    assert!(
        db.truncate_messages_from("s1", cut).is_err(),
        "an unreadable surviving row must propagate as an error"
    );
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        let msgs: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages WHERE session_id='s1'", [], |r| r.get(0))
            .unwrap();
        let fts_after: i64 = conn
            .query_row("SELECT COUNT(*) FROM message_fts WHERE session_id='s1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(msgs, 3, "failed truncate must roll back the message delete");
        assert_eq!(fts_after, fts_before, "failed truncate must not lose FTS rows");
    }

    // clear_non_system_messages: an unreadable SURVIVING (system) row fails the
    // rebuild and rolls the delete back.
    db.create_session("s2", "T", ts).unwrap();
    db.add_message("s2", "system", "sys", None, ts).unwrap();
    let bad_sys = db.add_message("s2", "assistant", "reply", None, ts).unwrap();
    let keep_user = db.add_message("s2", "user", "question", None, ts).unwrap();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute(
            "UPDATE messages SET role = 'system', content = X'FF' WHERE id = ?1",
            rusqlite::params![bad_sys],
        )
        .unwrap();
    }
    let _ = keep_user;
    assert!(
        db.clear_non_system_messages("s2").is_err(),
        "an unreadable surviving row must propagate as an error"
    );
    let conn = rusqlite::Connection::open(&path).unwrap();
    let remaining: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id='s2' AND role != 'system'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 1, "failed clear must roll back deleting the user message");
}

// ===========================================================================
// #15/#17 jobs — duplicate window, bg_stop honest status
// ===========================================================================

struct JobHarness {
    state: Arc<ServerState>,
    reg: ToolRegistry,
    _rx: tokio::sync::mpsc::UnboundedReceiver<AgentCommand>,
    _dir: tempfile::TempDir,
}

fn job_harness() -> JobHarness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jobs.db");
    let (state, rx) = state_at(&path, "tok-jobs");
    state.db.create_session("s1", "jobs", &close_gui::now_iso()).unwrap();
    state.set_active_session("s1".to_string());
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    tools.read().register(RunShellTool);
    // A proc tool whose child ignores SIGTERM and does NOT hard-kill itself on
    // cancel — lets bg_stop's own state semantics be observed.
    #[cfg(unix)]
    {
        let marker = dir.path().join("stubborn-ready");
        tools.read().register(FnTool::new(
            ToolSpec {
                name: "stubborn_proc".into(),
                description: "spawn a TERM-ignoring shell for bg_stop tests".into(),
                parameters: serde_json::json!({ "type": "object", "properties": {} }),
            },
            move |_args| {
                let script = format!(
                    "trap '' TERM; echo ready > '{}'; while true; do sleep 1; done",
                    marker.display()
                );
                let mut child = std::process::Command::new("/bin/sh")
                    .arg("-c")
                    .arg(script)
                    .spawn()?;
                let pid = child.id();
                process_registry::register_process(pid, "stubborn-call");
                let _ = child.wait();
                process_registry::unregister_process(pid);
                Ok("stubborn exited".to_string())
            },
        ));
    }
    let reg = ToolRegistry::new();
    close_gui::jobs::register_job_tools(
        &reg,
        state.clone(),
        tools,
        Arc::new(ProviderRegistry::new()),
    );
    JobHarness { state, reg, _rx: rx, _dir: dir }
}

fn job_call(h: &JobHarness, name: &str, args: Value) -> Value {
    let r = h
        .reg
        .execute(name, args, "v312-call")
        .unwrap_or_else(|e| panic!("{name} failed to execute: {e}"));
    serde_json::from_str(&r.output)
        .unwrap_or_else(|e| panic!("{name} did not return JSON ({e}): {}", r.output))
}

fn wait_job_status(state: &Arc<ServerState>, id: &str, want: &str, timeout: Duration) -> close_gui::db::BgJobRow {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(row) = state.db.bg_get(id).unwrap() {
            if row.status == want {
                return row;
            }
            if Instant::now() >= deadline {
                panic!("job {id} stayed {} (wanted {want})", row.status);
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct BlockingProvider {
    started: std::sync::mpsc::Sender<()>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
    calls: std::sync::atomic::AtomicUsize,
}

impl ModelProvider for BlockingProvider {
    fn id(&self) -> &str {
        "blocking"
    }
    fn model(&self) -> &str {
        "blocking-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            let _ = self.started.send(());
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10));
        }
        Ok(ChatResponse::text("blocking answer"))
    }
}

#[test]
fn agent_job_accepts_the_same_text_again_after_a_round_finished() {
    init_env();
    process_registry::reset_cancel();
    let h = job_harness();
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(MockProvider::new("mock", "mock-model", "bg answer"));
    let _guard = ProviderInherit::install(providers, "mock".to_string());

    let started = job_call(
        &h,
        "bg_start",
        json!({ "kind": "agent", "prompt": "please do the thing", "on_finish": "silent" }),
    );
    let id = started["job_id"].as_str().unwrap().to_string();
    wait_job_status(&h.state, &id, "succeeded", Duration::from_secs(20));

    let again = job_call(
        &h,
        "bg_append",
        json!({ "job_id": id, "content": "please do the thing" }),
    );
    let _ = job_call(&h, "bg_stop", json!({ "job_id": id, "force": true }));
    assert_eq!(
        again["outcome"], "activated",
        "the same text sent by the user after the round ended must start a new round, not be duplicate: {again}"
    );
}

#[test]
fn agent_job_still_reports_duplicate_for_the_in_flight_round() {
    init_env();
    process_registry::reset_cancel();
    let h = job_harness();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(BlockingProvider {
        started: started_tx,
        release: Mutex::new(release_rx),
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let _guard = ProviderInherit::install(providers, "blocking".to_string());

    let started = job_call(
        &h,
        "bg_start",
        json!({ "kind": "agent", "prompt": "hold on", "on_finish": "silent" }),
    );
    let id = started["job_id"].as_str().unwrap().to_string();
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("provider round must start");
    let dup = job_call(&h, "bg_append", json!({ "job_id": id, "content": "hold on" }));
    let _ = release_tx.send(());
    wait_job_status(&h.state, &id, "succeeded", Duration::from_secs(10));
    let _ = job_call(&h, "bg_stop", json!({ "job_id": id, "force": true }));
    assert_eq!(
        dup["outcome"], "duplicate",
        "the exact text already running in THIS round is still a duplicate: {dup}"
    );
}

#[cfg(unix)]
#[test]
fn bg_stop_leaves_a_sigterm_ignoring_job_stopping_not_canceled() {
    init_env();
    process_registry::reset_cancel();
    let h = job_harness();
    let marker = h._dir.path().join("stubborn-ready");
    let started = job_call(
        &h,
        "bg_start",
        json!({
            "kind": "proc",
            "tool": "stubborn_proc",
            "args": {},
            "on_finish": "silent"
        }),
    );
    let id = started["job_id"].as_str().unwrap().to_string();
    let task = format!("bgjob:{id}");
    // Wait until the shell has actually installed the TERM trap.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(marker.exists(), "shell never installed the TERM trap");
    assert!(!process_registry::pids_for_task(&task).is_empty(), "shell never registered a pid");

    let first = job_call(&h, "bg_stop", json!({ "job_id": id }));
    let row_after_first = h.state.db.bg_get(&id).unwrap().unwrap().status;

    // Cleanup / second phase: force stop must actually kill the tree.
    let forced = job_call(&h, "bg_stop", json!({ "job_id": id, "force": true }));
    for pid in process_registry::pids_for_task(&task) {
        process_registry::kill_process_tree(pid);
    }

    assert_eq!(
        first["status"], "stopping",
        "a live SIGTERM-ignoring process means the job is stopping, not canceled: {first}"
    );
    assert_eq!(row_after_first, "stopping", "DB status must not claim canceled while the process lives");
    assert_eq!(forced["status"], "canceled", "force=true must confirm termination and finalize canceled: {forced}");
}

#[test]
fn bg_stop_does_not_report_an_idle_waiter_for_a_finished_proc_job() {
    init_env();
    process_registry::reset_cancel();
    let h = job_harness();
    let started = job_call(
        &h,
        "bg_start",
        json!({
            "kind": "proc",
            "tool": "run_shell",
            "args": { "command": "echo finished" },
            "capture": "inline",
            "on_finish": "silent"
        }),
    );
    let id = started["job_id"].as_str().unwrap().to_string();
    wait_job_status(&h.state, &id, "succeeded", Duration::from_secs(20));

    let stop = job_call(&h, "bg_stop", json!({ "job_id": id }));
    assert_eq!(stop["status"], "succeeded");
    assert_eq!(
        stop["closed_idle_waiter"], false,
        "a finished proc job has no idle-waiter thread; its retained output handle is not one: {stop}"
    );
}

// ===========================================================================
// #18 workspace api_exec timeout — kill the whole process tree
// ===========================================================================

#[cfg(unix)]

#[tokio::test]
async fn workspace_exec_timeout_kills_descendant_processes() {
    init_env();
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("ws.db");
    let (state, _rx) = state_at(&db_path, "tok-ws");
    *state.workspace.roots.lock() = vec![dir.path().to_path_buf()];
    let app = close_gui::server::router(state);
    let pidfile = dir.path().join("child.pid");

    std::env::set_var("CLOSE_WORKSPACE_EXEC_TIMEOUT_SECS", "1");
    let cmd = format!(
        "sh -c 'sleep 10' & echo $! > '{}'; wait",
        pidfile.display()
    );
    let body = json!({ "cmd": cmd, "cwd": dir.path().to_string_lossy() });
    let req = Request::builder()
        .method("POST")
        .uri("/api/workspace/exec")
        .header("authorization", "Bearer tok-ws")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let collect = async {
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8_lossy(&bytes).to_string()
    };
    let text = match tokio::time::timeout(Duration::from_secs(8), collect).await {
        Ok(t) => t,
        Err(_) => {
            std::env::remove_var("CLOSE_WORKSPACE_EXEC_TIMEOUT_SECS");
            panic!("exec did not time out quickly (CLOSE_WORKSPACE_EXEC_TIMEOUT_SECS=1 ignored)");
        }
    };
    std::env::remove_var("CLOSE_WORKSPACE_EXEC_TIMEOUT_SECS");
    assert!(text.contains("timed out"), "expected timeout frame: {text}");

    let pid: i32 = std::fs::read_to_string(&pidfile)
        .expect("child pid file must exist")
        .trim()
        .parse()
        .expect("child pid");
    let mut alive = true;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let st = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        alive = st.map(|s| s.success()).unwrap_or(false);
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if alive {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status();
    }
    assert!(!alive, "descendant process {pid} survived the exec timeout");
}

// ===========================================================================
// #24 sanity: close_ops happy path still dispatches one task
// ===========================================================================

#[test]
fn close_dispatch_happy_path_still_works() {
    init_env();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ops_ok.db");
    let (state, rx) = state_at(&path, "tok-ok");
    let item = close_gui::items::create_item_owned(&state.db, "Goal", "goal", "", "s-close").unwrap();
    close_gui::items::plan_tasks(
        &state.db,
        &item.id,
        &[("write hero".to_string(), "acceptance".to_string())],
    )
    .unwrap();
    let reg = ToolRegistry::new();
    close_gui::close_ops::register_tools(&reg, state.clone());
    close_gui::close_ops::set_turn_session("s-close");
    let out = run_close_tool(&reg, "close_dispatch", json!({ "task": "1" })).unwrap();
    assert!(out.contains("dispatched"), "{out}");
    let sessions: i64 = {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.query_row("SELECT COUNT(*) FROM sessions WHERE kind='close_task'", [], |r| r.get(0))
            .unwrap()
    };
    let _ = rx;
    assert_eq!(sessions, 1, "a successful dispatch creates exactly one close_task session");
}
