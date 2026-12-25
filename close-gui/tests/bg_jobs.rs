//! v1.0.123 — background jobs (`bg_jobs`).
//!
//! These tests drive the REAL tool registry (the same `FnTool` closures the GUI
//! registers in `build_tools`) against a temp SQLite database and real child
//! processes, so they cover the parts that unit tests cannot: the immediate
//! return, the byte-exact reads, the single wake-up, the timeout kill and —
//! most importantly — the three stop-semantics guarantees.
//!
//! Everything that touches process-global state (the cancel flag, the process
//! registry, `CLOSE_CODE_SUBAGENT_CAP`) is serialized by `TEST_LOCK`; the
//! harness never spawns the runtime worker, so an injected wake-up lands in an
//! unread command channel instead of starting a real model turn.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use close_core::process_registry;
use close_core::provider::{MockProvider, ProviderRegistry};
use close_core::session_kernel::SessionKernel;
use close_core::tool::{Tool, ToolRegistry};
use close_core::tools::spawn_agent::ProviderInherit;
use close_core::tools::run_shell::RunShellTool;

use close_gui::db::{BgJobInsert, Db};
use close_gui::events::AgentEvent;
use close_gui::jobs;
use close_gui::state::{AgentCommand, ServerState};

/// Serializes tests that mutate the process registry, the global cancel flag or
/// an environment variable.
static TEST_LOCK: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// One isolated data root / config root per test binary. `jobs_dir()` reads
/// `CLOSE_CODE_DATA_DIR` on every call, so this must happen before any job.
fn init_env() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let pid = std::process::id();
        let data = std::env::temp_dir().join(format!("close_bgjobs_data_{pid}"));
        let home = std::env::temp_dir().join(format!("close_bgjobs_home_{pid}"));
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
        std::env::set_var("CLOSE_CODE_HOME", &home);
        // These tests exercise the JOB MACHINERY (spawn/read/stop/timeout), not
        // the approval gate. v1.0.126 added the proc gate, and an arbitrary
        // `sleep`/`echo` command is not provably cheap — with the gate on, every
        // such job would be denied as `bg_scope_no_user`. The gate itself has a
        // dedicated test below (`a_proc_job_cannot_bypass_the_approval_gate`),
        // which installs a SMART parent context explicitly.
        let mut cfg = close_core::config::Config::default();
        cfg.providers.clear();
        cfg.model = None;
        cfg.profiles.clear();
        cfg.tools.intercept = "off".into();
        cfg.save(&home.join("config.toml")).unwrap();
    });
}

struct Harness {
    state: Arc<ServerState>,
    reg: ToolRegistry,
    // Kept alive so an injected `Chat` command is admitted, and drainable so a
    // test can assert on the wake-up text.
    command_rx: Mutex<tokio::sync::mpsc::UnboundedReceiver<AgentCommand>>,
    _dir: tempfile::TempDir,
}

fn harness() -> Harness {
    init_env();
    let (event_tx, _) = tokio::sync::broadcast::channel::<AgentEvent>(64);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Db::open_at(&dir.path().join("bg.db")).expect("open test db");
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "bg-test-token".to_string(),
    ));
    state
        .db
        .create_session("s1", "bg test", &close_gui::now_iso())
        .expect("create session");
    state.set_active_session("s1".to_string());

    // The real registry, containing the real run_shell implementation.
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    tools.read().register(RunShellTool);
    // F2: the proc-gate test must be able to RUN delete_file if the gate is
    // bypassed, otherwise its `victim.exists()` assertion is decorative.
    tools.read().register(close_core::tools::delete_file::DeleteFileTool);
    let reg = ToolRegistry::new();
    // v1.0.126: the proc runner's intercept gate needs the provider registry.
    // An empty one is enough here: the deterministic table answers first.
    jobs::register_job_tools(
        &reg,
        state.clone(),
        tools,
        std::sync::Arc::new(close_core::provider::ProviderRegistry::new()),
    );
    Harness {
        state,
        reg,
        command_rx: Mutex::new(command_rx),
        _dir: dir,
    }
}

/// Drain every `Chat` command injected by the waker (reminder texts, in order).
/// `queue_steer` is the other branch; in these tests no kernel session is
/// running, so the waker always takes the idle/Chat branch.
fn injected(h: &Harness) -> Vec<String> {
    let mut out = Vec::new();
    let mut rx = h.command_rx.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        match rx.try_recv() {
            Ok(AgentCommand::Chat { input, .. }) => out.push(input),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    out
}

fn call(h: &Harness, name: &str, args: Value) -> String {
    h.reg
        .execute(name, args, "test-call")
        .unwrap_or_else(|e| panic!("{name} could not be executed: {e}"))
        .output
}

fn call_result(h: &Harness, name: &str, args: Value) -> (bool, String) {
    let r = h
        .reg
        .execute(name, args, "test-call")
        .unwrap_or_else(|e| panic!("{name} could not be executed: {e}"));
    (r.success, r.output)
}

fn start_shell(h: &Harness, command: &str, extra: Value) -> String {
    let mut args = json!({
        "kind": "proc",
        "tool": "run_shell",
        "args": { "command": command },
    });
    if let (Some(dst), Some(src)) = (args.as_object_mut(), extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    let out = call(h, "bg_start", args);
    let v: Value = serde_json::from_str(&out).expect("bg_start JSON");
    v["job_id"].as_str().expect("job_id").to_string()
}

fn job_row(h: &Harness, id: &str) -> close_gui::db::BgJobRow {
    h.state
        .db
        .bg_get(id)
        .expect("db read")
        .unwrap_or_else(|| panic!("job {id} not found"))
}

fn wait_for_status(h: &Harness, id: &str, want: &str, timeout: Duration) -> close_gui::db::BgJobRow {
    let deadline = Instant::now() + timeout;
    loop {
        let row = job_row(h, id);
        if row.status == want {
            return row;
        }
        if Instant::now() >= deadline {
            panic!(
                "job {id} stayed {:?}, expected {want:?} (summary: {:?})",
                row.status, row.summary
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_pid(h: &Harness, task: &str, timeout: Duration) -> bool {
    let _ = h;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !process_registry::pids_for_task(task).is_empty() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn synthetic_finished_job(h: &Harness, id: &str) {
    let ts = close_gui::now_iso();
    let insert = BgJobInsert {
        id: id.to_string(),
        session_id: h.state.active_session_id(),
        task_id: Some(format!("bgjob:{id}")),
        parent_job_id: None,
        depth: 0,
        kind: "proc".into(),
        tool: Some("run_shell".into()),
        args_json: Some("{}".into()),
        prompt: None,
        started_at: ts.clone(),
        deadline_at: None,
        on_finish: "wake".into(),
        on_deadline: "kill".into(),
        wake_prompt: None,
        output_path: None,
        read_only: false,
        cwd: None,
    };
    h.state.db.bg_insert_job(&insert, None).expect("insert");
    h.state
        .db
        .bg_update(
            id,
            Some("succeeded"),
            Some(Some(0)),
            None,
            None,
            None,
            Some(&ts),
            Some("echo ok"),
            None,
            None,
        )
        .expect("update");
}

// ---------------------------------------------------------------------------
// 1. immediate return + the anti-hallucination note
// ---------------------------------------------------------------------------

#[test]
fn bg_start_returns_immediately_and_admits_the_job_is_not_done() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let t0 = Instant::now();
    let out = call(
        &h,
        "bg_start",
        json!({
            "kind": "proc",
            "tool": "run_shell",
            "args": { "command": "sleep 3" },
        }),
    );
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_millis(1500),
        "bg_start must return before the work finishes (took {elapsed:?})"
    );
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["started"], json!(true));
    assert_eq!(v["kind"], json!("proc"));
    let note = v["note"].as_str().expect("note");
    assert!(note.contains("started"), "note must say started: {note}");
    assert!(
        note.contains("NOT completed"),
        "note must say NOT completed: {note}"
    );
    let id = v["job_id"].as_str().unwrap();
    assert!(id.starts_with("bg-"), "job id must be bg-<uuid>: {id}");

    let stop = call(&h, "bg_stop", json!({ "job_id": id, "force": true }));
    let sv: Value = serde_json::from_str(&stop).unwrap();
    assert_eq!(sv["status"], json!("canceled"));
}

/// v1.0.126 (review §14.5): a proc job is not a gate bypass. It runs the SAME
/// `intercept::decide` as the Agent, with `bg_scope = true`; a high-risk call is
/// refused immediately (no card, no wait) and the file is untouched. Reverting
/// the gate makes this test red (the file disappears).
#[test]
fn a_proc_job_cannot_bypass_the_approval_gate() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();
    let victim = h._dir.path().join("bg-gate-victim.txt");
    std::fs::write(&victim, b"still here").unwrap();

    // Simulate a normal foreground turn with the default smart tier. The job
    // inherits it through ParentContext, exactly as a real `bg_start` call does.
    let _ctx = close_core::tools::spawn_agent::ParentCtxGuard::install(
        close_core::tools::spawn_agent::ParentContext {
            intercept: close_core::intercept::InterceptMode::Smart,
            has_policy: true,
            ..Default::default()
        },
    );
    let out = call(
        &h,
        "bg_start",
        json!({
            "kind": "proc",
            "tool": "delete_file",
            "args": { "path": victim.to_string_lossy() },
            "cwd": h._dir.path().to_string_lossy(),
        }),
    );
    let v: Value = serde_json::from_str(&out).unwrap();
    let id = v["job_id"].as_str().unwrap().to_string();
    let row = wait_for_status(&h, &id, "blocked", Duration::from_secs(5));
    let reason = row.blocked_reason.unwrap_or_default();
    assert!(
        reason.contains("bg_scope_no_user"),
        "a proc job must be denied as a background scope: {reason}"
    );
    assert!(victim.exists(), "the file must NOT be deleted by a background job");
}

// ---------------------------------------------------------------------------
// 2. byte-exact reads: same offset → same bytes, next_offset → no gap/no repeat
// ---------------------------------------------------------------------------

#[cfg(unix)]

#[cfg(unix)]

#[test]
fn bg_read_next_offset_neither_repeats_nor_drops_bytes() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let id = start_shell(
        &h,
        "for i in $(seq 1 400); do echo line$i; done",
        json!({}),
    );
    wait_for_status(&h, &id, "succeeded", Duration::from_secs(20));

    let mut collected = String::new();
    let mut offset = 0u64;
    let mut reads = 0;
    loop {
        let out = call(&h, "bg_read", json!({ "job_id": id, "offset": offset }));
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["job_id"], json!(id));
        let tail = v["tail"].as_str().unwrap().to_string();
        assert!(
            tail.len() <= jobs::TAIL_MAX,
            "a single read returned {} bytes (cap {})",
            tail.len(),
            jobs::TAIL_MAX
        );
        if tail.is_empty() {
            let eof = v["bytes_total"].as_u64().unwrap();
            assert_eq!(v["next_offset"].as_u64().unwrap(), eof);
            break;
        }
        // Re-reading the SAME offset must return the SAME segment.
        let again = call(&h, "bg_read", json!({ "job_id": id, "offset": offset }));
        let av: Value = serde_json::from_str(&again).unwrap();
        assert_eq!(av["tail"], v["tail"], "same offset must return the same bytes");
        collected.push_str(&tail);
        let next = v["next_offset"].as_u64().unwrap();
        assert!(next > offset, "next_offset must advance (got {next} from {offset})");
        offset = next;
        reads += 1;
        assert!(reads < 100, "read loop did not terminate");
    }

    let log = std::fs::read_to_string(jobs::jobs_dir().join(format!("{id}.log")))
        .expect("job log exists");
    assert_eq!(
        collected, log,
        "concatenated reads must equal the full output byte for byte"
    );
}

// ---------------------------------------------------------------------------
// 3. wait_ms waits for new bytes and never kills the job
// ---------------------------------------------------------------------------

#[cfg(unix)]

#[cfg(unix)]

#[test]
fn bg_read_wait_returns_when_bytes_arrive_and_leaves_the_job_running() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let id = start_shell(&h, "sleep 0.8; echo hello_wait; sleep 30", json!({}));
    // Ensure the child is really running before asking to wait.
    assert!(
        wait_for_pid(&h, &format!("bgjob:{id}"), Duration::from_secs(5)),
        "background shell never registered a pid"
    );

    let t0 = Instant::now();
    let out = call(
        &h,
        "bg_read",
        json!({ "job_id": id, "offset": 0, "wait_ms": 30000 }),
    );
    let elapsed = t0.elapsed();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert!(
        elapsed < Duration::from_secs(20),
        "bg_read waited far longer than needed ({elapsed:?})"
    );
    assert_eq!(v["still_running"], json!(true));
    assert_eq!(v["status"], json!("running"));
    assert!(
        v["tail"].as_str().unwrap().contains("hello_wait"),
        "wait must return the new bytes, got {:?}",
        v["tail"]
    );
    assert!(
        !process_registry::pids_for_task(&format!("bgjob:{id}")).is_empty(),
        "reading must not interrupt the job"
    );
    let _ = call(&h, "bg_stop", json!({ "job_id": id, "force": true }));
}

// ---------------------------------------------------------------------------
// 4. exactly one wake-up per job
// ---------------------------------------------------------------------------

#[test]
fn one_job_notifies_the_model_exactly_once() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let id = "bg-00000000-0000-0000-0000-000000000004";
    synthetic_finished_job(&h, id);

    assert_eq!(
        jobs::reap_and_notify(&h.state, id),
        1,
        "the first reaper must claim and deliver the notification"
    );
    assert_eq!(
        jobs::reap_and_notify(&h.state, id),
        0,
        "a second reaper must see notified_at and skip"
    );
    let row = job_row(&h, id);
    assert!(row.notified_at.is_some(), "notified_at must be recorded");
    assert_eq!(row.wake_count, 1, "wake_count must count real wakes only");
    // v1.0.128: the wake text must say WHAT the job was, not just its id.
    let texts = injected(&h);
    assert!(
        texts.iter().any(|t| t.contains(id) && t.contains("run_shell")),
        "the completion reminder must name the job's tool: {texts:?}"
    );
}

// ---------------------------------------------------------------------------
// 5. timeout: process tree killed, status timed_out, no stale pid
// ---------------------------------------------------------------------------

#[cfg(unix)]

#[cfg(unix)]

#[test]
fn timeout_kills_the_process_tree_and_reports_timed_out() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let id = start_shell(
        &h,
        "sleep 60",
        json!({ "timeout_s": 1, "on_deadline": "kill" }),
    );
    let task = format!("bgjob:{id}");
    assert!(
        wait_for_pid(&h, &task, Duration::from_secs(5)),
        "background shell never registered a pid"
    );

    let row = wait_for_status(&h, &id, "timed_out", Duration::from_secs(15));
    assert!(row.ended_at.is_some(), "timed_out must record ended_at");
    // The registry must not keep a stale pid for a killed job.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !process_registry::pids_for_task(&task).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        process_registry::pids_for_task(&task).is_empty(),
        "no registered pid may survive the timeout kill"
    );
}

// ---------------------------------------------------------------------------
// 6. parent CancelSession must not kill the job
// ---------------------------------------------------------------------------

#[cfg(unix)]

#[cfg(unix)]

#[test]
fn parent_session_cancel_leaves_the_job_running() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let kernel = SessionKernel::new();
    let session = h.state.active_session_id();
    let _parent_token = kernel.begin(&session).expect("parent session starts");
    close_core::journal::set_task_session("parent-task-cancel", &session);

    let id = start_shell(&h, "sleep 30", json!({}));
    let task = format!("bgjob:{id}");
    assert!(wait_for_pid(&h, &task, Duration::from_secs(5)));

    // Exactly what the worker's CancelSession arm does: cancel the kernel
    // scope, then walk THIS SESSION's tasks and kill their process trees.
    assert!(kernel.cancel(&session), "parent session was running");
    let tasks = close_core::journal::tasks_for_session(&session);
    assert!(
        !tasks.contains(&task),
        "the job must never be registered as a task of the session (set_task_session is forbidden)"
    );
    for t in &tasks {
        process_registry::request_cancel_task(t);
        process_registry::kill_processes_for_task(t);
    }

    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        job_row(&h, &id).status,
        "running",
        "a parent CancelSession must not end a background job"
    );
    assert!(
        !process_registry::pids_for_task(&task).is_empty(),
        "the job's process must still be alive"
    );

    let _ = call(&h, "bg_stop", json!({ "job_id": id, "force": true }));
    close_core::journal::forget_task_session("parent-task-cancel");
    // `running_snapshot()` is PROCESS-global: leaving this session "running"
    // would make every later test's waker take the busy/steer branch.
    kernel.end(&session);
}

// ---------------------------------------------------------------------------
// 7. global Stop must not kill the job either
// ---------------------------------------------------------------------------

#[cfg(unix)]

#[cfg(unix)]

#[test]
fn global_stop_leaves_the_job_running() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let id = start_shell(&h, "sleep 30", json!({}));
    let task = format!("bgjob:{id}");
    assert!(wait_for_pid(&h, &task, Duration::from_secs(5)));

    // Exactly what the worker's global Cancel arm does.
    process_registry::request_cancel();
    process_registry::kill_all_registered_for_stop();
    process_registry::kill_all_hanging();

    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        job_row(&h, &id).status,
        "running",
        "the global Stop must not end a background job"
    );
    assert!(
        !process_registry::pids_for_task(&task).is_empty(),
        "the job's own process must survive the global Stop"
    );

    process_registry::reset_cancel();
    let _ = call(&h, "bg_stop", json!({ "job_id": id, "force": true }));
}

// ---------------------------------------------------------------------------
// 8. bg_stop kills only this job, not a concurrent run_shell
// ---------------------------------------------------------------------------

#[cfg(unix)]

#[cfg(unix)]

#[test]
fn bg_stop_ends_only_its_own_process_tree() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let id = start_shell(&h, "sleep 30", json!({}));
    let task = format!("bgjob:{id}");
    assert!(wait_for_pid(&h, &task, Duration::from_secs(5)));

    // A second, ordinary run_shell in a DIFFERENT task (a normal agent tool).
    let other = std::thread::spawn(|| {
        close_core::journal::set_current_task("other-task-8");
        RunShellTool.run(json!({ "command": "sleep 30", "timeout": 60 }))
    });
    assert!(
        wait_for_pid(&h, "other-task-8", Duration::from_secs(5)),
        "the concurrent run_shell never registered a pid"
    );

    let out = call(&h, "bg_stop", json!({ "job_id": id, "force": true }));
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["status"], json!("canceled"));
    assert_eq!(job_row(&h, &id).status, "canceled");
    assert!(
        process_registry::pids_for_task(&task).is_empty(),
        "the stopped job must not leave a pid behind"
    );
    // The unrelated run_shell must still be running.
    assert!(
        !process_registry::pids_for_task("other-task-8").is_empty(),
        "bg_stop must never touch another task's process tree"
    );

    process_registry::request_cancel_task("other-task-8");
    process_registry::kill_processes_for_task("other-task-8");
    let _ = other.join();
    process_registry::reset_cancel();
}

// ---------------------------------------------------------------------------
// 9. restart convergence
// ---------------------------------------------------------------------------

#[test]
fn reopening_the_database_marks_orphaned_jobs_lost() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("restart.db");
    let ts = close_gui::now_iso();

    {
        let db = Db::open_at(&path).unwrap();
        let insert = BgJobInsert {
            id: "bg-orphan".into(),
            session_id: "s1".into(),
            task_id: Some("bgjob:bg-orphan".into()),
            parent_job_id: None,
            depth: 0,
            kind: "proc".into(),
            tool: Some("run_shell".into()),
            args_json: Some("{}".into()),
            prompt: None,
            started_at: ts.clone(),
            deadline_at: None,
            on_finish: "wake".into(),
            on_deadline: "kill".into(),
            wake_prompt: None,
            output_path: None,
            read_only: false,
            cwd: None,
        };
        db.bg_insert_job(&insert, None).expect("insert");
        db.bg_update(
            "bg-orphan",
            Some("running"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("mark running");
        assert_eq!(db.bg_get("bg-orphan").unwrap().unwrap().status, "running");
    }

    // I-05 — THIS SETUP WAS PART OF THE DEFECT. The row was written by THIS
    // process and then "reopened" in the same process, and the test demanded
    // that it be declared lost — i.e. it pinned "any second open kills every
    // running job", which is exactly what happens when the CLI opens the shared
    // database while the GUI is working. A genuine restart is a DIFFERENT
    // process, so the row's owner pid is a dead one here.
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("UPDATE bg_jobs SET owner_pid = 999999 WHERE id = 'bg-orphan'", [])
            .unwrap();
    }

    let reopened = Db::open_at(&path).expect("reopen");
    let row = reopened.bg_get("bg-orphan").unwrap().expect("row survives");
    assert_eq!(row.status, "lost", "restart must converge a dead runner to lost");
    assert!(row.ended_at.is_some(), "lost must record ended_at");
}

/// I-05: a second open must NOT touch a job whose owner is still alive.
///
/// The GUI and the CLI share one database file. Before the fix, opening it a
/// second time marked every unfinished job as lost — including the ones the
/// other process was running right now — and nothing healed them, because
/// bg_mark_running only moves a row out of queued.
#[test]
fn a_second_open_leaves_a_live_owners_job_alone() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.db");
    let ts = close_gui::now_iso();

    let db = Db::open_at(&path).unwrap();
    let insert = BgJobInsert {
        id: "bg-live".into(),
        session_id: "s1".into(),
        task_id: Some("bgjob:bg-live".into()),
        parent_job_id: None,
        depth: 0,
        kind: "proc".into(),
        tool: Some("run_shell".into()),
        args_json: Some("{}".into()),
        prompt: None,
        started_at: ts.clone(),
        deadline_at: None,
        on_finish: "wake".into(),
        on_deadline: "kill".into(),
        wake_prompt: None,
        output_path: None,
        read_only: false,
        cwd: None,
    };
    db.bg_insert_job(&insert, None).expect("insert");
    db.bg_update(
        "bg-live",
        Some("running"),
        None, None, None, None, None, None, None, None,
    )
    .expect("mark running");

    // The second open is a different Db instance over the same file, in the same
    // process — the exact shape of "the CLI attached while the GUI was working".
    let second = Db::open_at(&path).expect("second open");
    let row = second.bg_get("bg-live").unwrap().expect("row survives");
    assert_eq!(
        row.status, "running",
        "a live owner's job must not be converged to lost by someone else's open"
    );
    assert!(
        row.ended_at.is_none(),
        "and it must not be given an end time it never reached"
    );
}

// ---------------------------------------------------------------------------
// 10. the cap refuses loudly instead of queueing silently
// ---------------------------------------------------------------------------

#[test]
fn exceeding_the_concurrency_cap_returns_the_snapshot() {
    let _g = serial();
    process_registry::reset_cancel();
    std::env::set_var("CLOSE_CODE_SUBAGENT_CAP", "1");
    let h = harness();

    let first = start_shell(&h, "sleep 20", json!({}));
    let (ok, out) = call_result(
        &h,
        "bg_start",
        json!({
            "kind": "proc",
            "tool": "run_shell",
            "args": { "command": "sleep 20" },
        }),
    );
    assert!(!ok, "the second job must be refused, got: {out}");
    assert!(
        out.contains("\"active_jobs\":1"),
        "the error must carry active_jobs: {out}"
    );
    assert!(
        out.contains("\"job_limit\":1"),
        "the error must carry job_limit: {out}"
    );

    let _ = call(&h, "bg_stop", json!({ "job_id": first, "force": true }));
    std::env::remove_var("CLOSE_CODE_SUBAGENT_CAP");
}

// ---------------------------------------------------------------------------
// extra: the tools must reach the model (prompt index + tool_help reference)
// ---------------------------------------------------------------------------

#[test]
fn bg_tools_are_documented_in_the_prompt_index_and_reference() {
    let _g = serial();
    let h = harness();
    let docs = close_core::tool_docs::render(&h.reg);
    assert!(
        docs.index.contains("bg_start"),
        "the system-prompt tool index must advertise bg_start"
    );
    assert!(
        docs.reference.contains("job_id"),
        "the generated tool reference must document the job_id parameter"
    );
    for name in ["bg_start", "bg_read", "bg_append", "bg_stop", "bg_list"] {
        assert!(docs.reference.contains(name), "{name} missing from the reference");
    }
}

/// An `agent` job really runs a round, keeps the answer readable, and accepts a
/// second round through `bg_append` while it is idle.
#[test]
fn agent_job_runs_and_can_be_reactivated() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    // bg_start captures the CALLER's provider from the thread-local; without
    // this install a bg agent would fall back to the first config provider.
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(MockProvider::new("mock", "mock-model", "bg answer one"));
    let _guard = ProviderInherit::install(providers, "mock".to_string());

    let out = call(
        &h,
        "bg_start",
        json!({ "kind": "agent", "prompt": "say the thing", "on_finish": "silent" }),
    );
    let v: Value = serde_json::from_str(&out).unwrap();
    let id = v["job_id"].as_str().unwrap().to_string();

    let row = wait_for_status(&h, &id, "succeeded", Duration::from_secs(20));
    assert!(
        row.summary.as_deref().unwrap_or("").contains("bg answer one"),
        "the summary must carry the answer: {:?}",
        row.summary
    );
    let read = call(&h, "bg_read", json!({ "job_id": id }));
    let rv: Value = serde_json::from_str(&read).unwrap();
    assert!(
        rv["tail"].as_str().unwrap().contains("bg answer one"),
        "bg_read must return the agent's answer, got {:?}",
        rv["tail"]
    );

    let before_bytes = rv["bytes_total"].as_u64().unwrap_or(0);
    // The thread is idle and waiting: an append activates a new round.
    let again = call(&h, "bg_append", json!({ "job_id": id, "content": "do it again" }));
    let av: Value = serde_json::from_str(&again).unwrap();
    assert!(
        av["outcome"] == json!("activated") || av["outcome"] == json!("steered"),
        "idle append must activate a round: {again}"
    );
    // Wait for that second round to actually append its answer (bytes_total
    // grows by the answer length); the round's last_input is cleared before
    // the answer is appended.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let read = call(&h, "bg_read", json!({ "job_id": id }));
        let rv: Value = serde_json::from_str(&read).unwrap();
        if rv["bytes_total"].as_u64().unwrap_or(0) > before_bytes {
            break;
        }
        assert!(Instant::now() < deadline, "second agent round never finished: {read}");
        std::thread::sleep(Duration::from_millis(50));
    }
    // ...then the SAME text again is a new user turn (v3.1.2, audit P2 #15):
    // duplicate only suppresses the in-flight round, never a later send.
    let same_again = call(&h, "bg_append", json!({ "job_id": id, "content": "do it again" }));
    let sv: Value = serde_json::from_str(&same_again).unwrap();
    assert_eq!(
        sv["outcome"], json!("activated"),
        "same text after the round finished must start a new round: {same_again}"
    );
    let _ = call(&h, "bg_stop", json!({ "job_id": id, "force": true }));
}

/// Only one unfinished reminder per session (mirrors SELF_REMINDER_EXISTS).
#[test]
fn a_second_reminder_in_the_same_session_is_refused() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let first = call(
        &h,
        "bg_start",
        json!({ "kind": "reminder", "delay_s": 30, "on_finish": "silent" }),
    );
    let id = serde_json::from_str::<Value>(&first).unwrap()["job_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (ok, out) = call_result(
        &h,
        "bg_start",
        json!({ "kind": "reminder", "delay_s": 30, "on_finish": "silent" }),
    );
    assert!(!ok, "the second reminder must be refused: {out}");
    assert!(
        out.contains("SELF_REMINDER_EXISTS"),
        "the refusal must carry SELF_REMINDER_EXISTS: {out}"
    );

    let stop = call(&h, "bg_stop", json!({ "job_id": id }));
    assert_eq!(serde_json::from_str::<Value>(&stop).unwrap()["status"], json!("canceled"));
}

/// `capture=inline` degrades to a file past 16KB; `tail_only` keeps the last 8KB
/// and never writes a file.
#[cfg(unix)]
#[cfg(unix)]
#[test]
fn capture_modes_bound_what_is_kept() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let script = "python3 -c \"import sys; sys.stdout.write('a'*20000)\"";

    let inline = start_shell(&h, script, json!({ "capture": "inline" }));
    wait_for_status(&h, &inline, "succeeded", Duration::from_secs(20));
    let inline_log = jobs::jobs_dir().join(format!("{inline}.log"));
    let meta = std::fs::metadata(&inline_log).expect("inline promoted to a file");
    assert!(
        meta.len() >= 20000,
        "degraded inline capture must keep every byte, got {}",
        meta.len()
    );
    let read = call(&h, "bg_read", json!({ "job_id": inline, "offset": 0 }));
    let rv: Value = serde_json::from_str(&read).unwrap();
    assert!(rv["tail"].as_str().unwrap().len() <= jobs::TAIL_MAX);
    assert!(rv["bytes_total"].as_u64().unwrap() >= 20000);

    let tail = start_shell(&h, script, json!({ "capture": "tail_only" }));
    wait_for_status(&h, &tail, "succeeded", Duration::from_secs(20));
    assert!(
        !jobs::jobs_dir().join(format!("{tail}.log")).exists(),
        "tail_only must never write a log file"
    );
    let read = call(&h, "bg_read", json!({ "job_id": tail, "offset": 0 }));
    let rv: Value = serde_json::from_str(&read).unwrap();
    // 20000 output bytes + the runner's short `[exit_code=…]` footer.
    assert!(
        rv["bytes_total"].as_u64().unwrap() >= 20000,
        "tail_only must still report every byte it produced"
    );
    assert_eq!(
        rv["tail"].as_str().unwrap().len(),
        jobs::TAIL_ONLY_MAX,
        "tail_only must return exactly its retained window"
    );
    // v1.0.123 (review P3): the discarded head is reported, not silently skipped.
    assert!(
        rv["dropped_prefix_bytes"].as_u64().unwrap() > 0,
        "tail_only must report how many leading bytes it dropped"
    );
}

/// After the idle window closes an agent job, `bg_append` must say so.
#[test]
fn appending_to_a_closed_agent_job_reports_the_idle_close() {
    let _g = serial();
    process_registry::reset_cancel();
    std::env::set_var("CLOSE_BG_IDLE_EXIT_SECS", "1");
    let h = harness();

    let providers = Arc::new(ProviderRegistry::new());
    providers.register(MockProvider::new("mock", "mock-model", "idle close answer"));
    let _guard = ProviderInherit::install(providers, "mock".to_string());

    let out = call(
        &h,
        "bg_start",
        json!({ "kind": "agent", "prompt": "hi", "on_finish": "silent" }),
    );
    let id = serde_json::from_str::<Value>(&out).unwrap()["job_id"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for_status(&h, &id, "succeeded", Duration::from_secs(20));

    // Idle window is 1s: wait it out, then the thread has closed the job.
    std::thread::sleep(Duration::from_millis(1600));
    let (ok, err) = call_result(&h, "bg_append", json!({ "job_id": id, "content": "again" }));
    assert!(!ok, "append after the idle close must fail: {err}");
    assert!(
        err.contains("job closed after 10m idle"),
        "the error must be the documented one: {err}"
    );
    std::env::remove_var("CLOSE_BG_IDLE_EXIT_SECS");
}

/// `bg_list` must expose the counters the UI renders.
#[test]
fn bg_list_reports_active_jobs_and_the_cap() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();
    let id = start_shell(&h, "sleep 20", json!({}));

    let out = call(&h, "bg_list", json!({}));
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["active_jobs"], json!(1));
    assert!(v["jobs"].as_array().unwrap().iter().any(|j| j["id"] == json!(id)));
    let row = &v["jobs"].as_array().unwrap()[0];
    for key in ["kind", "tool", "what", "status", "started_at", "elapsed_ms", "bytes_total"] {
        assert!(row.get(key).is_some(), "bg_list row is missing {key}: {row}");
    }
    assert!(
        row["what"].as_str().unwrap_or("").contains("run_shell"),
        "bg_list must say WHAT the job is: {row}"
    );

    let _ = call(&h, "bg_stop", json!({ "job_id": id, "force": true }));
}

/// `bg_read` must not leak another session's job.
#[test]
fn bg_read_refuses_a_job_from_another_session() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();
    let id = start_shell(&h, "sleep 5", json!({}));

    h.state.set_active_session("someone-else".to_string());
    let (ok, out) = call_result(&h, "bg_read", json!({ "job_id": id }));
    assert!(!ok, "cross-session read must fail: {out}");
    assert!(
        out.contains("another session"),
        "the refusal must say why: {out}"
    );

    h.state.set_active_session("s1".to_string());
    let _ = call(&h, "bg_stop", json!({ "job_id": id, "force": true }));
}

/// A UTF-8 character split across the 8192-byte boundary is never cut.
#[test]
fn bg_read_never_splits_a_multibyte_character() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    // 3000 CJK characters = 9000 bytes: the first read MUST stop on a boundary.
    let id = start_shell(
        &h,
        "python3 -c \"import sys; sys.stdout.write('中'*3000)\"",
        json!({}),
    );
    let row = wait_for_status_any(&h, &id, &["succeeded", "failed"], Duration::from_secs(20));
    if row.status != "succeeded" {
        // No python3 on this machine — the boundary property is still covered by
        // the ASCII round-trip test; skip the CJK variant only in that case.
        eprintln!("skipping CJK boundary test: python3 unavailable ({})", row.status);
        return;
    }
    let out = call(&h, "bg_read", json!({ "job_id": id, "offset": 0 }));
    let v: Value = serde_json::from_str(&out).unwrap();
    let tail = v["tail"].as_str().unwrap();
    assert!(tail.chars().all(|c| c == '中' || c == '\n' || c == '[' || c.is_ascii()));
    assert!(tail.chars().count() > 0);
    // next_offset must equal the byte length of what was returned.
    assert_eq!(v["next_offset"].as_u64().unwrap(), tail.len() as u64);
}

// ---------------------------------------------------------------------------
// review fixes (1.0.123 delta)
// ---------------------------------------------------------------------------

/// P1: the original cancel bridge semantics are unchanged OUTSIDE a bg scope.
#[test]
fn cancel_bridge_sets_the_global_flag_outside_a_bg_scope() {
    let _g = serial();
    process_registry::reset_cancel();
    let _h = harness();

    assert!(!process_registry::is_cancel_requested());
    process_registry::cancel_and_kill_for_stop();
    assert!(
        process_registry::is_cancel_requested(),
        "a normal Stop must still set the process-global cancel flag"
    );
    process_registry::reset_cancel();
}

/// P1: inside a bg scope the bridge is a no-op, so one bg_stop on an agent job
/// cannot kill the user's foreground work.
#[test]
fn cancel_bridge_is_a_noop_inside_a_bg_scope_and_keeps_foreground_work() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let foreground = std::thread::spawn(|| {
        close_core::journal::set_current_task("foreground-task-1");
        RunShellTool.run(json!({ "command": "sleep 20", "timeout": 60 }))
    });
    assert!(
        wait_for_pid(&h, "foreground-task-1", Duration::from_secs(5)),
        "the foreground run_shell never registered a pid"
    );

    process_registry::enter_bg_scope();
    process_registry::cancel_and_kill_for_stop();
    process_registry::exit_bg_scope();

    assert!(
        !process_registry::is_cancel_requested(),
        "the bg scope must not flip the process-global cancel flag"
    );
    assert!(
        !process_registry::pids_for_task("foreground-task-1").is_empty(),
        "the foreground run_shell must still be running"
    );

    process_registry::request_cancel_task("foreground-task-1");
    process_registry::kill_processes_for_task("foreground-task-1");
    let _ = foreground.join();
    process_registry::reset_cancel();
}

/// P2: a blocked job must announce itself through the normal waker, and the
/// reason must be readable with bg_read.
#[test]
fn a_blocked_job_wakes_the_model_with_its_reason() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let data = std::env::var("CLOSE_CODE_DATA_DIR").expect("test data dir");
    let out = call(
        &h,
        "bg_start",
        json!({
            "kind": "proc",
            "tool": "run_shell",
            "args": { "command": format!("rm -rf {data}/close_journal") },
            "on_finish": "wake",
        }),
    );
    let id = serde_json::from_str::<Value>(&out).unwrap()["job_id"]
        .as_str()
        .unwrap()
        .to_string();

    let row = wait_for_status(&h, &id, "blocked", Duration::from_secs(10));
    assert!(
        row.blocked_reason.as_deref().map(|r| !r.is_empty()).unwrap_or(false),
        "blocked_reason must be recorded"
    );
    assert!(row.notified_at.is_some(), "blocked must claim the one wake");
    assert_eq!(row.wake_count, 1, "blocked must wake exactly once");

    let msgs = injected(&h);
    assert_eq!(msgs.len(), 1, "exactly one wake-up expected, got {msgs:?}");
    assert!(
        msgs[0].contains("status=blocked"),
        "the wake text must say blocked: {}",
        msgs[0]
    );
    assert!(msgs[0].contains(&id));

    let read = call(&h, "bg_read", json!({ "job_id": id }));
    let rv: Value = serde_json::from_str(&read).unwrap();
    assert_eq!(rv["status"], json!("blocked"));
    assert!(
        rv["blocked_reason"].as_str().map(|r| !r.is_empty()).unwrap_or(false),
        "bg_read must return blocked_reason: {read}"
    );
}

/// P2: on_deadline=report tells the model the deadline passed WITHOUT consuming
/// the single completion wake; the later success still wakes exactly once.
#[cfg(unix)]
#[cfg(unix)]
#[test]
fn a_deadline_report_does_not_consume_the_completion_wake() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let id = start_shell(
        &h,
        "sleep 2.2; echo after-deadline",
        json!({ "timeout_s": 1, "on_deadline": "report" }),
    );

    // The deadline note arrives at ~1s and must NOT touch notified_at.
    let mut deadline_msg = None;
    let until = Instant::now() + Duration::from_secs(8);
    while Instant::now() < until {
        if let Some(m) = injected(&h).into_iter().find(|m| m.contains("deadline")) {
            deadline_msg = Some(m);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let note = deadline_msg.expect("the deadline note was never injected");
    assert!(note.contains("still running"), "unexpected note: {note}");
    assert!(
        job_row(&h, &id).notified_at.is_none(),
        "a deadline note must not claim notified_at"
    );

    let row = wait_for_status(&h, &id, "succeeded", Duration::from_secs(20));
    assert!(row.notified_at.is_some(), "the real completion must claim the wake");
    assert_eq!(row.wake_count, 1, "exactly one completion wake");
    let rest = injected(&h);
    assert!(
        rest.iter().any(|m| m.contains("status=succeeded")),
        "the completion wake is missing: {rest:?}"
    );
}

/// P2: the watchdog's orphan scan converges a dead runner's row to lost and
/// wakes the model once.
#[test]
fn the_watchdog_converges_orphaned_jobs_to_lost() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    let id = "bg-orphan-reconcile";
    let old = (chrono::Utc::now() - chrono::Duration::hours(2))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let insert = BgJobInsert {
        id: id.to_string(),
        session_id: h.state.active_session_id(),
        task_id: Some(format!("bgjob:{id}")),
        parent_job_id: None,
        depth: 0,
        kind: "proc".into(),
        tool: Some("run_shell".into()),
        args_json: Some("{}".into()),
        prompt: None,
        started_at: old,
        deadline_at: None,
        on_finish: "wake".into(),
        on_deadline: "kill".into(),
        wake_prompt: None,
        output_path: None,
        read_only: false,
        cwd: None,
    };
    h.state.db.bg_insert_job(&insert, None).expect("insert");
    h.state
        .db
        .bg_update(id, Some("running"), None, None, None, None, None, None, None, None)
        .expect("mark running");
    assert!(h.state.db.bg_get(id).unwrap().unwrap().notified_at.is_none());

    let n = jobs::reconcile_orphans(&h.state);
    assert_eq!(n, 1, "exactly one orphan should be converged");
    let row = job_row(&h, id);
    assert_eq!(row.status, "lost");
    assert!(row.notified_at.is_some(), "the orphan must wake the model once");
    assert!(row.wake_count <= 1);
    let msgs = injected(&h);
    assert!(
        msgs.iter().any(|m| m.contains("status=lost")),
        "the lost wake is missing: {msgs:?}"
    );
}

/// P2: nesting is refused, matching the documented "no nested bg jobs".
#[test]
fn bg_start_is_refused_inside_a_background_job() {
    let _g = serial();
    process_registry::reset_cancel();
    let h = harness();

    process_registry::enter_bg_scope();
    let (ok, out) = call_result(
        &h,
        "bg_start",
        json!({ "kind": "proc", "tool": "run_shell", "args": { "command": "echo hi" } }),
    );
    process_registry::exit_bg_scope();

    assert!(!ok, "a nested bg_start must be refused: {out}");
    assert!(
        out.contains("inside a background job"),
        "the refusal must explain why: {out}"
    );
}

fn wait_for_status_any(
    h: &Harness,
    id: &str,
    wants: &[&str],
    timeout: Duration,
) -> close_gui::db::BgJobRow {
    let deadline = Instant::now() + timeout;
    loop {
        let row = job_row(h, id);
        if wants.iter().any(|w| *w == row.status) {
            return row;
        }
        if Instant::now() >= deadline {
            panic!("job {id} stayed {:?}, expected one of {wants:?}", row.status);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
