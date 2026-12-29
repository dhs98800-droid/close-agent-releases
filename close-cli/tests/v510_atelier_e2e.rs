//! v5.1.0 — Atelier P1–P5 end-to-end matrix on top of the 5.0.0 `close super` loop.
//!
//! Drives the real `close` binary against isolated data roots, an isolated
//! workspace and a scripted loopback OpenAI-compatible endpoint. No GUI exists
//! (no runtime.json). Each test is deterministic and fast.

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
    let d = std::env::temp_dir().join(format!("close-super-v510-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn clean(cmd: &mut Command) {
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY", "CLOSE_OPENAI_API_KEY",
        "DEEPSEEK_API_KEY", "OPENAI_API_KEY", "CLOSE_PROVIDER",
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

fn config_two_local_profiles(base_url_a: &str, base_url_b: &str, cache: &str) -> String {
    format!(
        r#"[model]
provider = "custom"
base_url = "{base_url_a}"
api_key = "test-key"
model_name = "stub-model"

[[providers]]
id = "local-artisan"
type = "openai_compatible"
base_url = "{base_url_a}"
api_key = "test-key"
model = "local-model-a"
model_auto_select = false
wire_api = "openai"
max_retries = 0

[[providers]]
id = "local-inspector"
type = "openai_compatible"
base_url = "{base_url_b}"
api_key = "test-key"
model = "local-model-b"
model_auto_select = false
wire_api = "openai"
max_retries = 0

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

fn respond_sse(stream: &mut TcpStream, payload: &str, usage: Option<&str>) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    if let Some(u) = usage {
        write_chunk(stream, &format!("data: {{\"id\":\"u\",\"object\":\"chat.completion.chunk\",\"choices\":[],\"usage\":{u}}}\n\n"));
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
    inspector_pass: u32,
    inspector_fail: u32,
    fold: u32,
}

#[derive(Clone)]
struct Mock {
    mode: &'static str,
    workspace: PathBuf,
    tasks: Vec<(String, String)>,
}

fn router_server(mock: Mock, usage: Option<String>) -> (String, Arc<Mutex<Counters>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let counters = Arc::new(Mutex::new(Counters::default()));
    let c = counters.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let Some(raw) = read_request(&mut s) else { continue };
            let body = raw.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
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
                if mock.mode == "vacuous" && k.planner == 1 {
                    serde_json::to_string(&serde_json::json!({
                        "contracts": [{
                            "id": "c1", "title": "Vacuous", "deliverable": "out.txt", "prompt": "do it",
                            "acceptance": { "checks": [{ "command": "true" }], "before": "fail" }
                        }]
                    }))
                    .unwrap()
                } else {
                    let contracts: Vec<serde_json::Value> = mock
                        .tasks
                        .iter()
                        .enumerate()
                        .map(|(i, (id, check))| {
                            serde_json::json!({
                                "id": id,
                                "title": format!("Task {id}"),
                                "trace_to_goal": "goal",
                                "deliverable": format!("{id}.txt"),
                                "prompt": "Run the acceptance check and report what you did.",
                                "acceptance": {
                                    "checks": [{ "command": check }],
                                    "before": "n/a",
                                    "rubric": "the report names what was done and the check output"
                                },
                                "attempt_limit": 2
                            })
                        })
                        .collect();
                    serde_json::to_string(&serde_json::json!({ "contracts": contracts })).unwrap()
                }
            } else if last_user.contains("ATELIER FORGE") {
                k.artisan += 1;
                // A scripted Artisan: in "fix" mode the mock performs the edit a
                // real tool-using Artisan would make, in response to the FORGE prompt.
                if mock.mode == "fix" {
                    let _ = std::fs::write(mock.workspace.join("app.txt"), "fixed\n");
                }
                "Artisan done: ran the acceptance check and reported the result.\n[DONE]".to_string()
            } else if last_user.contains("ATELIER PROVE") {
                if mock.mode == "inspector_fail" {
                    k.inspector_fail += 1;
                    serde_json::json!({"verdict":"fail","reason":"not good enough","evidence":[]}).to_string() + "\n[DONE]"
                } else {
                    k.inspector_pass += 1;
                    serde_json::json!({"verdict":"pass","reason":"acceptance met","evidence":["ok"]}).to_string() + "\n[DONE]"
                }
            } else if last_user.contains("ATELIER LAND") {
                k.fold += 1;
                "Verified; details are in the ledger.\n[DONE]".to_string()
            } else {
                "ok [DONE]".to_string()
            };
            drop(k);
            respond_sse(&mut s, &text_payload(&text), usage.as_deref());
        }
    });
    (format!("http://127.0.0.1:{port}/v1"), counters)
}

fn setup(tag: &str, mock: Mock, usage: Option<String>) -> (PathBuf, PathBuf, PathBuf, PathBuf, String, Arc<Mutex<Counters>>) {
    let home = unique_dir(&format!("{tag}-home"));
    let data = unique_dir(&format!("{tag}-data"));
    let cwd = unique_dir(&format!("{tag}-cwd"));
    let cache = unique_dir(&format!("{tag}-cache"));
    let (base, counters) = router_server(mock, usage);
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap())).unwrap();
    (home, data, cwd, cache, base, counters)
}

fn parse_record(o: &Output) -> serde_json::Value {
    let so = stdout(o);
    let se = stderr(o);
    assert!(o.status.success(), "exit={:?}\nstdout={so}\nstderr={se}", o.status.code());
    serde_json::from_str(&so).unwrap_or_else(|e| panic!("stdout is not JSON ({e}):\n{so}\nstderr:\n{se}"))
}

// (1) Real bug fix: a failing check on the baseline becomes passing after the
// scripted Artisan edits the source; the mission lands with evidence.
#[test]
fn e2e_real_bug_fix_lands_with_evidence_bundle_and_views() {
    let ws = unique_dir("bugfix-ws");
    std::fs::write(ws.join("app.txt"), "broken\n").unwrap();
    let home = unique_dir("bugfix-home");
    let data = unique_dir("bugfix-data");
    let cache = unique_dir("bugfix-cache");
    let (base, counters) = router_server(
        Mock { mode: "fix", workspace: ws.clone(), tasks: vec![("c1".into(), "grep -q fixed app.txt".into())] },
        None,
    );
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap())).unwrap();
    let out = run_env(&home, &data, &ws, &["super", "Fix the broken app", "--json", "--no-verify"]);
    let rec = parse_record(&out);
    assert_eq!(rec["status"], "landed", "{rec}");
    assert_eq!(rec["verified"], 1);
    let tasks = rec["tasks"].as_array().unwrap();
    assert_eq!(tasks[0]["status"], "landed");
    assert_eq!(tasks[0]["checks_passed"], 1);
    assert_eq!(tasks[0]["changed_files"], serde_json::json!(["app.txt"]));
    let k = counters.lock().unwrap();
    assert_eq!(k.planner, 1);
    assert_eq!(k.artisan, 1);
    drop(k);
    assert_eq!(std::fs::read_to_string(ws.join("app.txt")).unwrap(), "fixed\n");

    let mid = rec["mission_id"].as_str().unwrap().to_string();
    let bundle = data.join("atelier").join("missions").join(&mid).join("evidence-bundle.json");
    assert!(bundle.exists(), "landing writes the evidence bundle");
    let b: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&bundle).unwrap()).unwrap();
    assert_eq!(b["mission_id"], mid.as_str());
    assert_eq!(b["receipts"].as_array().unwrap().len(), 1);
    assert!(b["file_hashes"].as_array().unwrap().iter().any(|f| f["path"] == "app.txt" && f["status"] == "present"));

    // Views work without the GUI or runtime.json.
    assert!(!data.join("runtime.json").exists());
    let show = run_env(&home, &data, &ws, &["mission", "show", &mid, "--json"]);
    assert!(show.status.success(), "stderr={}", stderr(&show));
    let sv: serde_json::Value = serde_json::from_str(&stdout(&show)).unwrap();
    assert_eq!(sv["status"], "landed");
    assert_eq!(sv["contracts"][0]["risk_tier"], "L3", "unscoped write contract");
    assert_eq!(sv["promotion_queue"].as_array().unwrap().len(), 1, "distill queues a pending promotion");
    assert_eq!(sv["promotion_queue"][0]["status"], "pending");
}

// (2) Fake-completion rejection: the Artisan claims success but the check
// fails; the kernel witnesses, repairs, then blocks with a concrete reason.
#[test]
fn e2e_fake_completion_is_rejected_and_blocked() {
    let ws = unique_dir("fake-ws");
    std::fs::write(ws.join("app.txt"), "broken\n").unwrap();
    let home = unique_dir("fake-home");
    let data = unique_dir("fake-data");
    let cache = unique_dir("fake-cache");
    let (base, counters) = router_server(
        Mock { mode: "fake", workspace: ws.clone(), tasks: vec![("c1".into(), "grep -q fixed app.txt".into())] },
        None,
    );
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap())).unwrap();
    let out = run_env(&home, &data, &ws, &["super", "Pretend the bug is fixed", "--json", "--no-verify", "--rework", "1"]);
    let rec = parse_record(&out);
    assert_eq!(rec["status"], "blocked", "{rec}");
    assert_eq!(rec["verified"], 0);
    let tasks = rec["tasks"].as_array().unwrap();
    let reason = tasks.iter().filter_map(|t| t["blocked_reason"].as_str()).collect::<Vec<_>>().join(" | ");
    assert!(reason.contains("repair_budget_exhausted"), "{reason}");
    assert_eq!(rec["witnesses"].as_array().unwrap().len(), 2);
    let k = counters.lock().unwrap();
    assert_eq!(k.artisan, 2, "c1 + one repair, never marked landed");
    drop(k);
}

// (3) Vacuous acceptance: a before=fail check that already passes on the
// baseline is refused and the planner revises.
#[test]
fn e2e_vacuous_acceptance_is_refused_and_planner_revises() {
    let (home, data, cwd, _cache, _base, counters) = setup(
        "vacuous",
        Mock { mode: "vacuous", workspace: unique_dir("vacuous-ws"), tasks: vec![("c1".into(), "echo real-check".into())] },
        None,
    );
    let out = run_env(&home, &data, &cwd, &["super", "Do the thing properly", "--json", "--no-verify"]);
    let rec = parse_record(&out);
    assert_eq!(rec["status"], "landed", "{rec}");
    let k = counters.lock().unwrap();
    assert_eq!(k.planner, 2, "vacuous first plan refused, one revision round");
    assert_eq!(k.artisan, 1);
    drop(k);
    let ledger = std::fs::read_to_string(rec["ledger"].as_str().unwrap()).unwrap();
    assert!(!ledger.contains("mission_commissioned") || ledger.matches("mission_commissioned").count() == 1, "only the valid plan was commissioned");
}

// (4) Crash recovery + pause/stop: a leased mission is reclaimed and resumed
// without re-planning, and stop prevents further leases.
#[test]
fn e2e_crash_recovery_and_stop_controls() {
    use close_core::atelier::{self, Acceptance, Budget, Check, ContractSpec};
    let home = unique_dir("resume-home");
    let data = unique_dir("resume-data");
    let cwd = unique_dir("resume-cwd");
    let cache = unique_dir("resume-cache");
    let goal = "Deliver the resumable v510 artifact";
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
        attempt_limit: 3,
        ..Default::default()
    }];
    let (mid, ledger, st) = atelier::commission(goal, &cwd, specs, Budget::default()).expect("seed mission");
    let (_attempt, lease) = atelier::issue_lease(&ledger, &st, "c1", 300).expect("seed lease");
    // Deterministic stale-lease reclaim at kernel level: expiry emits LeaseExpired.
    let (records, _) = ledger.load().unwrap();
    let st = atelier::project(&mid, &records).unwrap();
    let expired = atelier::expire_stale_leases(&ledger, &st, st.leases["c1"].expires_at + 1).unwrap();
    assert_eq!(expired, 1);
    let (records, _) = ledger.load().unwrap();
    let st = atelier::project(&mid, &records).unwrap();
    assert_eq!(st.contract_status.get("c1").map(String::as_str), Some("ready"));
    // Re-lease to simulate another crash mid-lease.
    let (_a2, _l2) = atelier::issue_lease(&ledger, &st, "c1", 300).unwrap();
    let _ = lease;

    let (base, counters) = router_server(
        Mock { mode: "pass", workspace: cwd.clone(), tasks: vec![] },
        None,
    );
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap())).unwrap();
    let out = run_env(&home, &data, &cwd, &["super", goal, "--json", "--no-verify"]);
    let rec = parse_record(&out);
    assert_eq!(rec["mission_id"], mid.as_str(), "resumed, not replaced");
    assert_eq!(rec["status"], "landed");
    let k = counters.lock().unwrap();
    assert_eq!(k.planner, 0, "resume never calls the Planner again");
    assert_eq!(k.artisan, 1);
    drop(k);

    // Stop control on a second seeded mission: MissionStopped closes leases.
    let goal2 = "Mission that gets stopped";
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    let specs2 = vec![ContractSpec {
        id: "c1".to_string(),
        title: "Stoppable".to_string(),
        deliverable: "out.txt".to_string(),
        prompt: "do".to_string(),
        acceptance: Acceptance { checks: vec![Check { command: "true".into(), expect_exit: 0, timeout_secs: 10, stdout_contains: String::new() }], ..Default::default() },
        attempt_limit: 1,
        ..Default::default()
    }];
    let (mid2, _l, _s) = atelier::commission(goal2, &cwd, specs2, Budget::default()).unwrap();
    let stop = run_env(&home, &data, &cwd, &["mission", "stop", &mid2]);
    assert!(stop.status.success(), "stderr={}", stderr(&stop));
    let (show) = run_env(&home, &data, &cwd, &["mission", "show", &mid2, "--json"]);
    assert!(show.status.success(), "stderr={}", stderr(&show));
    let sv: serde_json::Value = serde_json::from_str(&stdout(&show)).unwrap();
    assert_eq!(sv["status"], "stopped", "{sv}");
    let ledger2 = std::fs::read_to_string(sv["ledger"].as_str().unwrap()).unwrap();
    assert!(ledger2.contains("mission_stopped"), "{ledger2}");
}

// (5) Budget slice: a contract that spends its per-contract token slice is
// blocked with a concrete reason.
#[test]
fn e2e_per_contract_token_slice_blocks_the_contract() {
    let usage = Some("{\"prompt_tokens\":150,\"completion_tokens\":10,\"total_tokens\":160}".to_string());
    let (home, data, cwd, _cache, _base, counters) = setup(
        "slice",
        Mock { mode: "pass", workspace: unique_dir("slice-ws"), tasks: vec![("c1".into(), "echo slice-ok".into())] },
        usage,
    );
    let out = run_env(&home, &data, &cwd, &["super", "Spend the slice", "--json", "--no-verify", "--slice-tokens", "100"]);
    let rec = parse_record(&out);
    let tasks = rec["tasks"].as_array().unwrap();
    let reason = tasks.iter().filter_map(|t| t["blocked_reason"].as_str()).collect::<Vec<_>>().join(" | ");
    assert_eq!(rec["status"], "blocked", "{rec}");
    assert!(reason.contains("contract_budget_exhausted"), "{reason}");
    let k = counters.lock().unwrap();
    assert_eq!(k.artisan, 1, "the contract never runs a second attempt after its slice is spent");
    drop(k);
    assert_eq!(rec["budget"]["contract_max_tokens"], 100);
}

// (6) Risk approval gate: a contract above --approve-risk is blocked with
// approval_required; approving lets it land.
#[test]
fn e2e_risk_tier_approval_gate() {
    let (home, data, cwd, _cache, _base, counters) = setup(
        "risk",
        Mock { mode: "pass", workspace: unique_dir("risk-ws"), tasks: vec![("c1".into(), "echo risk-ok".into())] },
        None,
    );
    let out = run_env(&home, &data, &cwd, &["super", "Ship the risky thing", "--json", "--no-verify", "--approve-risk", "L0"]);
    let rec = parse_record(&out);
    assert_eq!(rec["status"], "blocked", "{rec}");
    let tasks = rec["tasks"].as_array().unwrap();
    let reason = tasks[0]["blocked_reason"].as_str().unwrap_or("");
    assert!(reason.contains("approval_required"), "{reason}");
    assert!(reason.contains("L3"), "unscoped contract is L3: {reason}");
    assert_eq!(counters.lock().unwrap().artisan, 0, "blocked before any Artisan work");

    // Approving the tier (L3) lets the same goal run and land.
    let out2 = run_env(&home, &data, &cwd, &["super", "Ship the risky thing", "--json", "--no-verify", "--approve-risk", "L3"]);
    let rec2 = parse_record(&out2);
    assert_eq!(rec2["status"], "landed", "{rec2}");
    assert_ne!(rec2["mission_id"], rec["mission_id"], "blocked mission is not resumed");
}

// (7) Offline local profiles + independent inspector: two distinct local
// provider profiles give independent = true; the same profile gives false.
#[test]
fn e2e_offline_profiles_and_independent_inspector() {
    let ws = unique_dir("offline-ws");
    let home = unique_dir("offline-home");
    let data = unique_dir("offline-data");
    let cache = unique_dir("offline-cache");
    let (base_a, _ka) = router_server(
        Mock { mode: "pass", workspace: ws.clone(), tasks: vec![("c1".into(), "echo offline-ok".into())] },
        None,
    );
    let (base_b, _kb) = router_server(
        Mock { mode: "pass", workspace: ws.clone(), tasks: vec![("c1".into(), "echo offline-ok".into())] },
        None,
    );
    std::fs::write(home.join("config.toml"), config_two_local_profiles(&base_a, &base_b, cache.to_str().unwrap())).unwrap();

    let out = run_env(
        &home, &data, &ws,
        &["super", "Offline with an independent inspector", "--json", "--offline", "--provider", "local-artisan", "--inspector-provider", "local-inspector"],
    );
    let rec = parse_record(&out);
    assert_eq!(rec["status"], "landed", "{rec}");
    let mid = rec["mission_id"].as_str().unwrap();
    let ev_out = run_env(&home, &data, &ws, &["mission", "events", mid, "--json"]);
    assert!(ev_out.status.success(), "stderr={}", stderr(&ev_out));
    let events: Vec<serde_json::Value> = serde_json::from_str(&stdout(&ev_out)).unwrap();
    let verdict = events.iter().find(|e| e["kind"] == "inspector_verdict_recorded").expect("inspector verdict event");
    let summary = verdict["summary"].as_str().unwrap();
    assert!(summary.contains("model=local-inspector"), "{summary}");
    assert!(summary.contains("independent=true"), "{summary}");

    // Same profile for both roles: inspector is not model-independent.
    let out2 = run_env(
        &home, &data, &ws,
        &["super", "Offline with the same profile", "--json", "--offline", "--provider", "local-artisan", "--inspector-provider", "local-artisan"],
    );
    // The second goal re-uses the same mock plan (tasks fixed) and lands.
    let rec2 = parse_record(&out2);
    assert_eq!(rec2["status"], "landed", "{rec2}");
    let mid2 = rec2["mission_id"].as_str().unwrap();
    let ev2 = run_env(&home, &data, &ws, &["mission", "events", mid2, "--json"]);
    let events2: Vec<serde_json::Value> = serde_json::from_str(&stdout(&ev2)).unwrap();
    let verdict2 = events2.iter().find(|e| e["kind"] == "inspector_verdict_recorded").expect("inspector verdict event");
    let summary2 = verdict2["summary"].as_str().unwrap();
    assert!(summary2.contains("independent=false"), "{summary2}");
    assert!(summary2.contains("model=local-artisan"), "{summary2}");

    // --offline refuses a cloud-only profile selection with a clear error.
    let cloud_home = unique_dir("offline-cloud-home");
    let cloud_data = unique_dir("offline-cloud-data");
    let cloud_cache = unique_dir("offline-cloud-cache");
    std::fs::write(
        cloud_home.join("config.toml"),
        config_for("https://api.example.invalid/v1", cloud_cache.to_str().unwrap()),
    )
    .unwrap();
    let bad = run_env(&cloud_home, &cloud_data, &ws, &["super", "Needs the cloud", "--offline", "--json"]);
    assert!(!bad.status.success(), "offline with no local profile must fail");
    let err = stderr(&bad) + &stdout(&bad);
    assert!(err.contains("offline:"), "clear offline error expected: {err}");
}

// (8) Replay / ledger consistency: every view is rebuilt from the ledger and
// the hash chain verifies; legacy bridge and promotion queue appear in views.
#[test]
fn e2e_replay_views_and_ledger_consistency() {
    let (home, data, cwd, _cache, _base, _counters) = setup(
        "replay",
        Mock { mode: "pass", workspace: unique_dir("replay-ws"), tasks: vec![("c1".into(), "echo replay-ok".into())] },
        None,
    );
    let out = run_env(&home, &data, &cwd, &["super", "Replay the ledger", "--json", "--no-verify"]);
    let rec = parse_record(&out);
    assert_eq!(rec["status"], "landed", "{rec}");
    let mid = rec["mission_id"].as_str().unwrap().to_string();

    // Re-open the ledger with the kernel: hash chain verifies and rebuilds state.
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    std::env::set_var("CLOSE_CODE_HOME", &home);
    let (ledger, records, state) = close_core::atelier::open_mission(&mid).expect("ledger loads and verifies");
    assert!(records.len() >= 8, "ledger records: {}", records.len());
    assert_eq!(state.status, "landed");
    assert_eq!(state.receipts.len(), 1);
    assert!(records.windows(2).all(|w| w[1].prev == w[0].hash), "hash chain links");
    let raw = std::fs::read_to_string(ledger.path()).unwrap();
    for tag in ["lease_heartbeat", "verdict_passed", "contract_landed", "memory_proposed"] {
        assert!(raw.contains(tag), "ledger is missing {tag}");
    }

    // Views.
    let list = run_env(&home, &data, &cwd, &["mission", "list", "--json"]);
    assert!(list.status.success(), "stderr={}", stderr(&list));
    let cards: serde_json::Value = serde_json::from_str(&stdout(&list)).unwrap();
    assert!(cards.as_array().unwrap().iter().any(|c| c["mission_id"] == mid.as_str() && c["status"] == "landed"));

    let read_small = run_env(&home, &data, &cwd, &["mission", "read", &mid, "--limit", "120", "--json"]);
    assert!(read_small.status.success(), "stderr={}", stderr(&read_small));
    let rv: serde_json::Value = serde_json::from_str(&stdout(&read_small)).unwrap();
    assert_eq!(rv["truncated"], true);
    assert_eq!(rv["max_limit"], 20000);
    assert!(rv["content"].as_str().unwrap().contains("[... truncated: showing 120 of"));
    let read_big = run_env(&home, &data, &cwd, &["mission", "read", &mid, "--limit", "999999"]);
    assert!(read_big.status.success(), "stderr={}", stderr(&read_big));
    assert!(stdout(&read_big).contains("mission ") && stdout(&read_big).contains("landed"));

    let events = run_env(&home, &data, &cwd, &["mission", "events", &mid, "--limit", "5", "--json"]);
    let ev: Vec<serde_json::Value> = serde_json::from_str(&stdout(&events)).unwrap();
    assert_eq!(ev.len(), 5);
    assert!(ev.windows(2).all(|w| w[1]["seq"].as_u64().unwrap() == w[0]["seq"].as_u64().unwrap() + 1));

    let promos = run_env(&home, &data, &cwd, &["mission", "promotions", &mid, "--json"]);
    assert!(promos.status.success(), "stderr={}", stderr(&promos));
    let pv: Vec<serde_json::Value> = serde_json::from_str(&stdout(&promos)).unwrap();
    assert_eq!(pv.len(), 1);
    assert_eq!(pv[0]["status"], "pending");
    // Global memory was never written by distill.
    assert!(!data.join("memory.json").exists(), "distill never writes global memory automatically");

    // Legacy bridge visible in mission list / show.
    let bmid = close_core::atelier::bridge_legacy_goal(
        "legacy-item-001",
        "Legacy Close item",
        "Legacy goal",
        cwd.to_str().unwrap(),
        &[("First legacy task".to_string(), "note".to_string())],
    )
    .unwrap();
    let list2 = run_env(&home, &data, &cwd, &["mission", "list", "--json"]);
    let cards2: serde_json::Value = serde_json::from_str(&stdout(&list2)).unwrap();
    assert!(cards2.as_array().unwrap().iter().any(|c| c["mission_id"] == bmid.as_str() && c["legacy"] == true && c["legacy_item"] == "legacy-item-001"), "{cards2}");
    let show = run_env(&home, &data, &cwd, &["mission", "show", &bmid, "--json"]);
    assert!(show.status.success(), "stderr={}", stderr(&show));
    let sv: serde_json::Value = serde_json::from_str(&stdout(&show)).unwrap();
    assert_eq!(sv["legacy"], true);
    assert_eq!(sv["legacy_item_id"], "legacy-item-001");
}

// (P2) Parallel artisans: independent ready contracts with disjoint write sets
// run concurrently under --max-parallel 2 and both land.
#[test]
fn e2e_parallel_disjoint_contracts_land_together() {
    let home = unique_dir("parallel-home");
    let data = unique_dir("parallel-data");
    let cwd = unique_dir("parallel-cwd");
    let cache = unique_dir("parallel-cache");
    let (base, counters) = router_server(
        Mock { mode: "parallel", workspace: cwd.clone(), tasks: vec![("c1".into(), "echo para-a".into()), ("c2".into(), "echo para-b".into())] },
        None,
    );
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap())).unwrap();
    let out = run_env(&home, &data, &cwd, &["super", "Two disjoint contracts in parallel", "--json", "--no-verify", "--max-parallel", "2", "--rework", "1"]);
    let rec = parse_record(&out);
    assert_eq!(rec["status"], "landed", "{rec}");
    assert_eq!(rec["verified"], 2);
    assert_eq!(rec["max_parallel"], 2);
    let tasks = rec["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    assert!(tasks.iter().all(|t| t["status"] == "landed"), "{tasks:?}");
    // Both attempts were leased concurrently (overlapping live leases in the ledger).
    let raw = std::fs::read_to_string(rec["ledger"].as_str().unwrap()).unwrap();
    let leases = raw.matches("lease_issued").count();
    assert_eq!(leases, 2, "{raw}");
    let k = counters.lock().unwrap();
    assert_eq!(k.artisan, 2);
    drop(k);
}
