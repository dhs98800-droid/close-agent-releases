//! v5.0.0 — `close super`: the local Atelier ("workshop paradigm") P0 slice, end to end.
//!
//! Drives the real `close` binary against an isolated data root and a scripted
//! loopback OpenAI-compatible endpoint. No GUI process exists in these tests:
//! the runtime directory has no runtime.json, and the mission still frames,
//! executes, proves, repairs, lands and persists into the shared Close store.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!("close-super-v500-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn clean(cmd: &mut Command) {
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY", "CLOSE_OPENAI_API_KEY",
        "DEEPSEEK_API_KEY", "OPENAI_API_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("NO_COLOR", "1");
}

fn run_env(home: &Path, data: &Path, cwd: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    clean(&mut cmd);
    cmd.args(args)
        .current_dir(cwd)
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .env("CLOSE_CODE_KEYRING", "memory")
        .output()
        .expect("run close")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn config_for(base_url: &str, cache: &str) -> String {
    format!(
        r#"providers = []

[model]
provider = "custom"
base_url = "{base_url}"
api_key = "test-key"
model_name = "stub-model"

[kernel]
max_tasks = 10
mem_limit_mb = 64

[runtime]
log_level = "warn"
cache_dir = "{cache}"
workers = 2

[plugins]
builtin_paths = []
user_paths = []
auto_load = false

[tools]
intercept = "off"
judge_enabled = false
sandbox = "workspace"
"#
    )
}

fn write_chunk(stream: &mut TcpStream, body: &str) {
    let _ = stream.write_all(format!("{:x}\r\n{}\r\n", body.len(), body).as_bytes());
}

fn respond_sse(stream: &mut TcpStream, payload: &str) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    write_chunk(stream, &format!("data: {payload}\n\n"));
    write_chunk(stream, "data: [DONE]\n\n");
    let _ = stream.write_all(b"0\r\n\r\n");
}

fn read_request(stream: &mut TcpStream) -> Option<String> {
    stream.set_read_timeout(Some(Duration::from_secs(15))).ok();
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let len = head
                .lines()
                .find_map(|l| {
                    let l = l.to_ascii_lowercase();
                    l.strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            let start = pos + 4;
            while buf.len() < start + len {
                let n = stream.read(&mut tmp).ok()?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            return Some(String::from_utf8_lossy(&buf).to_string());
        }
    }
}

fn text_payload(text: &str) -> String {
    format!(
        "{{\"id\":\"chatcmpl\",\"object\":\"chat.completion\",\"created\":1,\"model\":\"fake\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":{}}},\"finish_reason\":\"stop\"}}]}}",
        serde_json::to_string(text).unwrap()
    )
}

#[derive(Default)]
struct Counters {
    planner: u32,
    artisan: u32,
    inspector_c1: u32,
    inspector_other: u32,
    fold: u32,
}

fn plan_vacuous() -> String {
    serde_json::to_string(&serde_json::json!({
        "contracts": [{
            "id": "c1",
            "title": "Vacuous task",
            "trace_to_goal": "goal",
            "deliverable": "out.txt",
            "prompt": "do it",
            "acceptance": { "checks": [{ "command": "true" }], "before": "fail" }
        }]
    }))
    .unwrap()
}

fn plan_valid() -> String {
    serde_json::to_string(&serde_json::json!({
        "contracts": [
            {
                "id": "c1",
                "title": "Implement the first deliverable",
                "trace_to_goal": "first half of the goal",
                "deliverable": "first-ok output",
                "prompt": "Run the acceptance check and report what you did.",
                "acceptance": {
                    "checks": [{ "command": "echo first-ok" }, { "command": "echo second-check" }],
                    "before": "n/a",
                    "rubric": "The report names what was done and the check output"
                },
                "attempt_limit": 2
            },
            {
                "id": "c2",
                "title": "Implement the second deliverable",
                "trace_to_goal": "second half of the goal",
                "deliverable": "second-ok output",
                "prompt": "Run the acceptance check and report what you did.",
                "acceptance": {
                    "checks": [{ "command": "echo second-ok" }],
                    "before": "n/a"
                },
                "deps": ["c1"],
                "attempt_limit": 2
            }
        ]
    }))
    .unwrap()
}

fn plan_blocked() -> String {
    serde_json::to_string(&serde_json::json!({
        "contracts": [{
            "id": "c1",
            "title": "Impossible deliverable",
            "deliverable": "never",
            "prompt": "Try the task.",
            "acceptance": { "checks": [{ "command": "echo ok" }], "rubric": "must be perfect" },
            "attempt_limit": 1
        }]
    }))
    .unwrap()
}

/// One mock endpoint that routes by the latest role prompt in the request body:
/// Planner frames, Artisan runs, Inspector audits (c1's first audit fails so a
/// repair contract is created), Clerk folds. It also records what it saw.
fn router_server(mode: &'static str) -> (String, Arc<Mutex<Counters>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let counters = Arc::new(Mutex::new(Counters::default()));
    let c = counters.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let Some(raw) = read_request(&mut s) else { continue };
            let body = raw.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
            // Route by the LATEST user prompt only: a session transcript also
            // contains earlier turns, so matching the whole body would mis-route
            // the Clerk fold turn of the planner session.
            let last_user: String = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("messages").and_then(|m| m.as_array()).cloned())
                .and_then(|arr| {
                    arr.iter()
                        .rev()
                        .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
                        .cloned()
                })
                .map(|m| match m.get("content") {
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(serde_json::Value::Array(a)) => a
                        .iter()
                        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => String::new(),
                })
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| body.clone());
            let mut k = c.lock().unwrap();
            let text: String = if last_user.contains("ATELIER FRAME") {
                k.planner += 1;
                if mode == "blocked" {
                    plan_blocked()
                } else if k.planner == 1 {
                    // First plan is vacuous: the kernel must refuse it and the
                    // driver must ask the planner to revise.
                    plan_vacuous()
                } else {
                    plan_valid()
                }
            } else if last_user.contains("ATELIER FORGE") {
                k.artisan += 1;
                "Artisan done: ran the acceptance check and reported the result.\n[DONE]".to_string()
            } else if last_user.contains("ATELIER PROVE") {
                if mode == "blocked" {
                    k.inspector_other += 1;
                    serde_json::json!({"verdict":"fail","reason":"never good enough","evidence":[]}).to_string() + "
[DONE]"
                } else if last_user.contains("Contract c1:") {
                    k.inspector_c1 += 1;
                    if k.inspector_c1 == 1 {
                        // First audit fails -> kernel records a witness and the
                        // driver creates the repair contract c1.r1.
                        serde_json::json!({"verdict":"fail","reason":"the report does not name the check output","evidence":["report lacked command output"]}).to_string() + "
[DONE]"
                    } else {
                        serde_json::json!({"verdict":"pass","reason":"the repaired report names what was done","evidence":["echo first-ok"]}).to_string() + "
[DONE]"
                    }
                } else {
                    k.inspector_other += 1;
                    serde_json::json!({"verdict":"pass","reason":"acceptance met","evidence":["echo second-ok"]}).to_string() + "
[DONE]"
                }
            } else if last_user.contains("ATELIER LAND") {
                k.fold += 1;
                "Verified both contracts; details are in the ledger.\n[DONE]".to_string()
            } else {
                "ok [DONE]".to_string()
            };
            drop(k);
            respond_sse(&mut s, &text_payload(&text));
        }
    });
    (format!("http://127.0.0.1:{port}/v1"), counters)
}

#[test]
fn super_runs_the_full_atelier_loop_without_a_gui_and_persists_to_close() {
    let home = unique_dir("home");
    let data = unique_dir("data");
    let cwd = unique_dir("cwd");
    let cache = unique_dir("cache");
    let (base, counters) = router_server("land");
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap())).unwrap();

    let out = run_env(
        &home, &data, &cwd,
        &["super", "Ship both deliverables with verified evidence", "--json", "--rework", "2"],
    );
    let so = stdout(&out);
    let se = stderr(&out);
    assert!(out.status.success(), "exit={:?}\nstdout={so}\nstderr={se}", out.status.code());
    let rec: serde_json::Value = serde_json::from_str(&so)
        .unwrap_or_else(|e| panic!("stdout is not JSON ({e}):\n{so}\nstderr:\n{se}"));

    assert_eq!(rec["engine"], "atelier");
    assert_eq!(rec["paradigm"], "Atelier");
    assert_eq!(rec["status"], "landed", "{rec}");
    assert_eq!(rec["verified"], 2);
    assert_eq!(rec["total"], 2);
    assert!(rec["mission_id"].as_str().unwrap_or("").starts_with("m-"), "{rec}");
    assert!(!rec["item_id"].as_str().unwrap_or("").is_empty(), "{rec}");
    assert!(rec["final_report"].as_str().unwrap_or("").contains("Verified both contracts"), "{rec}");
    assert!(rec["memory_proposals"].as_array().map(|a| a.len()).unwrap_or(0) >= 1, "distill must propose: {rec}");

    let tasks = rec["tasks"].as_array().unwrap();
    let by_id = |id: &str| tasks.iter().find(|t| t["id"] == id).unwrap_or_else(|| panic!("missing task {id}: {tasks:?}"));
    assert_eq!(by_id("c1")["status"], "repaired", "the failing parent is superseded by the repair");
    assert_eq!(by_id("c1")["witnesses"], 1);
    assert_eq!(by_id("c1.r1")["status"], "landed");
    assert_eq!(by_id("c1.r1")["parent"], "c1");
    assert!(by_id("c1.r1")["caused_by"].is_string(), "repair carries the witness signature");
    assert_eq!(by_id("c1.r1")["checks_passed"], 2);
    assert_eq!(by_id("c2")["status"], "landed");
    assert_eq!(by_id("c2")["checks_passed"], 1);
    assert!(by_id("c1")["session_id"].as_str().is_some_and(|s| !s.is_empty()));

    let witnesses = rec["witnesses"].as_array().unwrap();
    assert_eq!(witnesses.len(), 1, "{witnesses:?}");
    assert_eq!(witnesses[0]["obligation"], "inspector");
    assert!(witnesses[0]["actual"].as_str().unwrap_or("").contains("fail"), "{witnesses:?}");

    let k = counters.lock().unwrap();
    assert_eq!(k.planner, 2, "the vacuous first plan forced exactly one revision round");
    assert_eq!(k.artisan, 3, "c1, repair c1.r1, c2");
    assert_eq!(k.inspector_c1, 1, "the first audit of c1 fails");
    assert_eq!(k.inspector_other, 2, "the repaired c1.r1 audit and the c2 audit pass");
    assert_eq!(k.fold, 1, "one final Clerk report");
    drop(k);

    // No GUI process wiring exists in the isolated tree.
    assert!(!data.join("runtime.json").exists(), "close super must not require or write runtime.json");

    // The ledger file exists and carries the hash-chained history.
    let ledger = rec["ledger"].as_str().unwrap();
    let ledger_text = std::fs::read_to_string(ledger).unwrap();
    let lines: Vec<&str> = ledger_text.lines().filter(|l| !l.trim().is_empty()).collect();
    assert!(lines.len() >= 10, "ledger lines: {}", lines.len());
    for tag in ["mission_commissioned", "lease_issued", "attempt_completed", "inspector_verdict_recorded", "witness_found", "repair_created", "verdict_passed", "contract_landed", "mission_landed", "memory_proposed"] {
        assert!(ledger_text.contains(tag), "ledger is missing {tag}\n{ledger_text}");
    }
    let proposal = Path::new(ledger).parent().unwrap().join("memory-proposals.json");
    assert!(proposal.exists(), "distill writes a local proposal file only");

    // Shared SQLite store: sessions and messages persisted for lead + children + inspector.
    let conn = rusqlite::Connection::open(data.join("close.db")).expect("open close.db");
    let sessions: i64 = conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0)).unwrap();
    assert!(sessions >= 5, "expected lead + c1 + repair + c2 + inspectors, got {sessions}");
    let messages: i64 = conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0)).unwrap();
    assert!(messages >= 8, "messages persisted: {messages}");
    let brief: String = conn
        .query_row("SELECT brief FROM items WHERE id=?1", [rec["item_id"].as_str().unwrap()], |r| r.get(0))
        .unwrap();
    assert!(brief.contains("Atelier mission"), "{brief}");
    assert!(brief.contains("Atelier witness"), "{brief}");
    assert!(brief.contains("Atelier landed"), "{brief}");
    assert!(brief.contains("Atelier final report"), "{brief}");

    // A second CLI process (still no GUI) reads the same Close item.
    let item_id = rec["item_id"].as_str().unwrap().to_string();
    let show = run_env(&home, &data, &cwd, &["item", "show", &item_id, "--json"]);
    assert!(show.status.success(), "stderr={}", stderr(&show));
    let detail: serde_json::Value = serde_json::from_str(&stdout(&show)).unwrap();
    assert_eq!(detail["status"], "done", "{detail}");
    let item_tasks = detail["tasks"].as_array().unwrap();
    assert!(item_tasks.len() >= 3, "Close item lists the dispatched contract sessions: {detail}");
}

#[test]
fn super_no_verify_skips_the_inspector_and_lands_on_deterministic_checks() {
    let home = unique_dir("home");
    let data = unique_dir("data");
    let cwd = unique_dir("cwd");
    let cache = unique_dir("cache");
    // Put a file in the workspace so the determinism of changed-file tracking is exercised too.
    std::fs::write(cwd.join("README.txt"), "fixture").unwrap();
    let (base, counters) = router_server("land");
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap())).unwrap();

    let out = run_env(&home, &data, &cwd, &["super", "Ship both deliverables with verified evidence", "--json", "--no-verify"]);
    assert!(out.status.success(), "stdout={}\nstderr={}", stdout(&out), stderr(&out));
    let rec: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(rec["status"], "landed", "{rec}");
    assert_eq!(rec["verify"], false);
    assert_eq!(rec["verified"], 2);
    let k = counters.lock().unwrap();
    assert_eq!(k.inspector_c1 + k.inspector_other, 0, "no inspector session when --no-verify");
    assert_eq!(k.artisan, 2);
}

#[test]
fn super_blocks_a_contract_when_the_repair_budget_is_spent() {
    let home = unique_dir("home");
    let data = unique_dir("data");
    let cwd = unique_dir("cwd");
    let cache = unique_dir("cache");
    let (base, _counters) = router_server("blocked");
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap())).unwrap();

    // The mock always fails every inspector audit; with rework=1 the kernel must
    // create exactly one repair contract and then block with a concrete reason.
    let out = run_env(&home, &data, &cwd, &["super", "An impossible goal", "--json", "--rework", "1"]);
    let so = stdout(&out);
    let se = stderr(&out);
    assert!(out.status.success(), "exit={:?}\nstdout={so}\nstderr={se}", out.status.code());
    let rec: serde_json::Value = serde_json::from_str(&so).unwrap_or_else(|e| panic!("bad json {e}: {so}\n{se}"));
    assert_eq!(rec["status"], "blocked", "{rec}");
    assert_eq!(rec["verified"], 0);
    let tasks = rec["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2, "c1 plus one repair: {tasks:?}");
    assert_eq!(tasks[0]["status"], "repaired", "root superseded by its one repair: {tasks:?}");
    assert_eq!(tasks[1]["status"], "blocked", "the repair blocked: {tasks:?}");
    let reason = tasks.iter().filter_map(|t| t["blocked_reason"].as_str()).collect::<Vec<_>>().join(" | ");
    assert!(reason.contains("repair_budget_exhausted"), "{reason}");
    assert_eq!(rec["witnesses"].as_array().unwrap().len(), 2, "root and repair witnesses recorded");
}

#[test]
fn super_resumes_an_interrupted_mission_from_the_ledger_without_replanning() {
    use close_core::atelier::{self, Acceptance, Budget, Check, ContractSpec};
    let home = unique_dir("home");
    let data = unique_dir("data");
    let cwd = unique_dir("cwd");
    let cache = unique_dir("cache");
    let goal = "Deliver the resumable artifact";
    // Seed a mission in the same data root and simulate a crash right after a
    // lease was issued: the process died before any attempt landed.
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    std::env::set_var("CLOSE_CODE_HOME", &home);
    let specs = vec![ContractSpec {
        id: "c1".to_string(),
        title: "Resumed contract".to_string(),
        trace_to_goal: "goal".to_string(),
        deliverable: "resumed-ok output".to_string(),
        prompt: "Run the acceptance check and report.".to_string(),
        acceptance: Acceptance {
            checks: vec![Check { command: "echo resumed-ok".to_string(), expect_exit: 0, timeout_secs: 30, stdout_contains: "resumed-ok".to_string() }],
            before: "n/a".to_string(),
            ..Default::default()
        },
        deps: Vec::new(),
        attempt_limit: 2,
        ..Default::default()
    }];
    let (mid, ledger, st) = atelier::commission(goal, &cwd, specs, Budget::default()).expect("commission seed mission");
    let (attempt, _lease) = atelier::issue_lease(&ledger, &st, "c1", 300).expect("seed lease");
    assert_eq!(attempt, 1);
    // The ledger now has a leased contract and an active mission: exactly the
    // on-disk state a killed process leaves behind.
    let (base, counters) = router_server("resume");
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap())).unwrap();

    let out = run_env(&home, &data, &cwd, &["super", goal, "--json", "--no-verify"]);
    let so = stdout(&out);
    let se = stderr(&out);
    assert!(out.status.success(), "exit={:?}\nstdout={so}\nstderr={se}", out.status.code());
    let rec: serde_json::Value = serde_json::from_str(&so).unwrap_or_else(|e| panic!("bad json {e}: {so}\n{se}"));
    assert_eq!(rec["mission_id"], mid.as_str(), "the interrupted mission is resumed, not replaced: {rec}");
    assert_eq!(rec["status"], "landed", "{rec}");
    assert_eq!(rec["verified"], 1);
    let k = counters.lock().unwrap();
    assert_eq!(k.planner, 0, "resume must not call the Planner again");
    assert_eq!(k.artisan, 1, "the expired lease is reclaimed and run once");
    drop(k);
    let tasks = rec["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["id"], "c1");
    assert_eq!(tasks[0]["status"], "landed");
    assert_eq!(tasks[0]["checks_passed"], 1);
    assert!(!rec["item_id"].as_str().unwrap_or("").is_empty(), "resume links a Close item for the ledger mission");
    let ledger_text = std::fs::read_to_string(rec["ledger"].as_str().unwrap()).unwrap();
    assert!(ledger_text.contains("mission_landed"), "{ledger_text}");
    assert!(!data.join("runtime.json").exists());
}

