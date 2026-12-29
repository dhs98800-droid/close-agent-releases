//! v5.1.0 — Atelier mission view API (GET /api/atelier/missions, GET /api/atelier/mission?id=).
//!
//! Drives the SHIPPED router (bearer-token gate included) against a real
//! Atelier ledger written through close_core::atelier on a temp data root.
//! Run with `--test-threads=1`: CLOSE_CODE_DATA_DIR is process-global.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

static CONFIG_LOCK: Mutex<()> = Mutex::new(());

fn init_env() {
    use std::sync::Once;
    static ENV: Once = Once::new();
    static STORE: Once = Once::new();
    ENV.call_once(|| {
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("close_v510_gui_home_{pid}"));
        let data = std::env::temp_dir().join(format!("close_v510_gui_data_{pid}"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    });
    STORE.call_once(|| {
        close_core::secrets::set_store(Arc::new(close_core::secrets::MemoryStore::new()));
    });
    close_core::config::Config::invalidate_cache();
}

fn data_dir() -> PathBuf {
    PathBuf::from(std::env::var("CLOSE_CODE_DATA_DIR").expect("CLOSE_CODE_DATA_DIR set by init_env"))
}

struct TestApp {
    app: axum::Router,
    token: String,
    _dir: tempfile::TempDir,
}

fn make_app() -> TestApp {
    init_env();
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_at(&dir.path().join("v510.db")).unwrap();
    let (event_tx, _events) = tokio::sync::broadcast::channel::<AgentEvent>(64);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = "v510-mission-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let app = router(state);
    TestApp { app, token, _dir: dir }
}

async fn get(app: &axum::Router, uri: &str, token: Option<&str>) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder().method("GET").uri(uri);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        serde_json::json!({ "raw": String::from_utf8_lossy(&bytes).to_string() })
    });
    (status, json)
}

fn max_string_len(v: &serde_json::Value, max: &mut usize) {
    match v {
        serde_json::Value::String(s) => *max = (*max).max(s.chars().count()),
        serde_json::Value::Array(items) => items.iter().for_each(|i| max_string_len(i, max)),
        serde_json::Value::Object(map) => map.values().for_each(|i| max_string_len(i, max)),
        _ => {}
    }
}

#[cfg(unix)]
mod ledger_fixtures {
    use close_core::atelier::{
        block_contract, commission, issue_lease, land_contract, open_mission, propose_memory,
        record_attempt, record_inspector, record_verdict_passed, record_witness,
        snapshot_workspace, verify_contract, witness_signature, Acceptance, AttemptRecord, Budget,
        Check, ContractSpec, InspectorVerdict, Witness,
    };

    fn spec(id: &str, title: &str, deliverable: &str, check_cmd: &str, deps: Vec<String>) -> ContractSpec {
        ContractSpec {
            id: id.to_string(),
            title: title.to_string(),
            trace_to_goal: "deliver the thing".to_string(),
            deliverable: deliverable.to_string(),
            prompt: format!("produce {deliverable}"),
            acceptance: Acceptance {
                checks: vec![Check {
                    command: check_cmd.to_string(),
                    expect_exit: 0,
                    timeout_secs: 15,
                    stdout_contains: String::new(),
                }],
                artifacts: vec![deliverable.to_string()],
                write_scope: vec![deliverable.to_string()],
                forbid: vec!["secret/**".to_string()],
                before: "n/a".to_string(),
                rubric: "the deliverable matches the goal".to_string(),
                ..Default::default()
            },
            deps,
            attempt_limit: 3,
            context: vec![],
            risk_tier: String::new(),
        }
    }

    /// One landed contract (a) + one blocked contract with a witness (b),
    /// plus an inspector verdict and a memory proposal. Returns the id.
    pub fn landed_and_blocked_mission(goal: &str, long_answer: Option<String>) -> String {
        let ws = tempfile::tempdir().unwrap();
        let specs = vec![
            spec("a", "Write the deliverable", "out.txt", "test -f out.txt", vec![]),
            spec("b", "Write the report", "report.md", "test -f report.md", vec!["a".to_string()]),
        ];
        let budget = Budget { max_tokens: 5000, wall_secs: 600, max_checks: 12, contract_max_tokens: 0 };
        let (id, ledger, state) = commission(goal, ws.path(), specs, budget).expect("commission");
        assert_eq!(id, state.mission_id);

        // Contract a: lease, attempt, pass the deterministic gate, land.
        let (attempt_a, _lease) = issue_lease(&ledger, &state, "a", 60).expect("lease a");
        let (_, _, st) = open_mission(&id).unwrap();
        let answer = long_answer.unwrap_or_else(|| "implemented out.txt".to_string());
        record_attempt(&ledger, &st, AttemptRecord {
            contract_id: "a".to_string(),
            attempt: attempt_a,
            session_id: "sess-a".to_string(),
            status: "done".to_string(),
            answer,
            model: "test-model".to_string(),
            tokens: 321,
            at: 0,
        }).unwrap();
        let (_, _, st) = open_mission(&id).unwrap();
        let before = snapshot_workspace(ws.path());
        std::fs::write(ws.path().join("out.txt"), "delivered\n").unwrap();
        let after = snapshot_workspace(ws.path());
        let contract_a = st.contracts.get("a").cloned().expect("contract a");
        let outcome = verify_contract(ws.path(), &contract_a, attempt_a, &before, &after);
        assert!(outcome.passed, "gate must pass: {:?}", outcome.witness);
        record_inspector(&ledger, &st, "a", attempt_a, InspectorVerdict {
            verdict: "pass".to_string(),
            reason: "required artifact exists and the check passes".to_string(),
            evidence: vec!["out.txt".to_string()],
            model: "test-inspector".to_string(),
            independent: true,
        }).unwrap();
        record_verdict_passed(&ledger, &st, "a", attempt_a, &outcome).unwrap();
        land_contract(&ledger, &st, "a", attempt_a, &outcome).unwrap();

        // Contract b: leased, failed attempt, witness, blocked. Blocking the
        // root blocks the mission.
        let (_, _, st) = open_mission(&id).unwrap();
        let (attempt_b, _lease_b) = issue_lease(&ledger, &st, "b", 60).expect("lease b");
        let (_, _, st) = open_mission(&id).unwrap();
        record_attempt(&ledger, &st, AttemptRecord {
            contract_id: "b".to_string(),
            attempt: attempt_b,
            session_id: "sess-b".to_string(),
            status: "failed".to_string(),
            answer: "could not finish the report".to_string(),
            model: "test-model".to_string(),
            tokens: 99,
            at: 0,
        }).unwrap();
        let (obligation, expected, actual, repro) = (
            "artifact",
            "report.md exists",
            "report.md is missing",
            "create report.md",
        );
        let w = Witness {
            contract_id: "b".to_string(),
            attempt: attempt_b,
            obligation: obligation.to_string(),
            expected: expected.to_string(),
            actual: actual.to_string(),
            repro: repro.to_string(),
            evidence_refs: vec!["artifact:report.md".to_string()],
            signature: witness_signature(obligation, expected, actual, repro),
        };
        let (_, _, st) = open_mission(&id).unwrap();
        record_witness(&ledger, &st, w).unwrap();
        let (_, _, st) = open_mission(&id).unwrap();
        block_contract(&ledger, &st, "b", "artifact missing after the attempt limit").unwrap();
        let (_, _, st) = open_mission(&id).unwrap();
        propose_memory(
            &ledger,
            &st,
            "Create the required artifact before finishing a contract.",
            vec!["out.txt".to_string()],
            "high",
        ).unwrap();
        id
    }

    /// One active mission whose single contract has a recorded attempt.
    pub fn active_mission_with_answer(goal: &str, answer: String) -> String {
        let ws = tempfile::tempdir().unwrap();
        let specs = vec![spec("c", "Only contract", "out.txt", "test -f out.txt", vec![])];
        let (id, ledger, state) = commission(goal, ws.path(), specs, Budget::default()).expect("commission");
        let (attempt, _) = issue_lease(&ledger, &state, "c", 60).expect("lease c");
        let (_, _, st) = open_mission(&id).unwrap();
        record_attempt(&ledger, &st, AttemptRecord {
            contract_id: "c".to_string(),
            attempt,
            session_id: "sess-c".to_string(),
            status: "done".to_string(),
            answer,
            model: "test-model".to_string(),
            tokens: 77,
            at: 0,
        }).unwrap();
        id
    }
}

#[cfg(unix)]
#[tokio::test]
async fn mission_list_and_detail_expose_atelier_view_fields() {
    let _g = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let t = make_app();
    let id = ledger_fixtures::landed_and_blocked_mission("ship the widget with proof", None);

    // --- list ---
    let (status, list) = get(&t.app, "/api/atelier/missions", Some(&t.token)).await;
    assert_eq!(status, StatusCode::OK, "list must be 200: {list}");
    assert_eq!(list["ok"], true);
    let missions = list["missions"].as_array().expect("missions array");
    let row = missions
        .iter()
        .find(|m| m["id"] == id.as_str())
        .unwrap_or_else(|| panic!("mission {id} missing from list: {list}"));
    assert_eq!(row["goal"], "ship the widget with proof");
    assert!(row["workspace"].as_str().unwrap().len() > 0);
    assert!(row["created_at"].as_u64().unwrap() > 0);
    assert_eq!(row["status"], "blocked");
    assert_eq!(row["contracts_total"], 2);
    assert_eq!(row["contracts_landed"], 1);
    assert_eq!(row["contracts_blocked"], 1);
    assert_eq!(row["witnesses"], 1);
    assert_eq!(row["tokens_used"], 420);
    assert_eq!(row["budget"]["max_tokens"], 5000);
    assert_eq!(row["budget"]["wall_secs"], 600);
    assert_eq!(row["budget"]["max_checks"], 12);
    assert!(row["event_count"].as_u64().unwrap() >= 8, "event_count: {}", row["event_count"]);

    // --- detail ---
    let uri = format!("/api/atelier/mission?id={id}");
    let (status, detail) = get(&t.app, &uri, Some(&t.token)).await;
    assert_eq!(status, StatusCode::OK, "detail must be 200: {detail}");
    assert_eq!(detail["ok"], true);
    assert_eq!(detail["id"], id.as_str());
    assert_eq!(detail["goal"], "ship the widget with proof");
    assert_eq!(detail["status"], "blocked");
    assert_eq!(detail["tokens_used"], 420);
    assert_eq!(detail["checks_run"], 1);
    assert_eq!(detail["budget"]["max_tokens"], 5000);
    assert!(detail["event_count"].as_u64().unwrap() >= 8);
    assert!(detail.get("events").is_none(), "raw ledger events must not be sent");

    let contracts = detail["contracts"].as_array().expect("contracts array");
    assert_eq!(contracts.len(), 2);
    let a = contracts.iter().find(|c| c["id"] == "a").expect("contract a");
    assert_eq!(a["title"], "Write the deliverable");
    assert_eq!(a["status"], "landed");
    assert!(a["parent"].is_null());
    assert_eq!(a["revision"], 0);
    assert_eq!(a["deps"].as_array().unwrap().len(), 0);
    assert_eq!(a["deliverable"], "out.txt");
    assert_eq!(a["attempts"], 1);
    assert_eq!(a["attempt_limit"], 3);
    assert_eq!(a["acceptance"]["checks"], 1);
    assert_eq!(a["acceptance"]["artifacts"], 1);
    assert_eq!(a["acceptance"]["write_scope"][0], "out.txt");
    assert_eq!(a["acceptance"]["forbid"][0], "secret/**");
    assert_eq!(a["acceptance"]["rubric"], "the deliverable matches the goal");
    assert_eq!(a["last_attempt"]["status"], "done");
    assert_eq!(a["last_attempt"]["answer"], "implemented out.txt");
    assert_eq!(a["last_attempt"]["tokens"], 321);
    assert_eq!(a["inspector"]["verdict"], "pass");
    assert_eq!(a["inspector"]["independent"], true);
    let receipt = &a["receipt"];
    assert_eq!(receipt["changed_files"][0], "out.txt");
    assert_eq!(receipt["checks"][0]["command"], "test -f out.txt");
    assert_eq!(receipt["checks"][0]["passed"], true);
    assert_eq!(receipt["checks"][0]["exit_code"], 0);
    assert_eq!(receipt["artifacts"][0], "out.txt");
    assert_eq!(receipt["attempts"], 1);
    assert!(receipt["at"].as_u64().unwrap() > 0);
    assert!(a["block_reason"].is_null());

    let b = contracts.iter().find(|c| c["id"] == "b").expect("contract b");
    assert_eq!(b["status"], "blocked");
    assert_eq!(b["deps"][0], "a");
    assert_eq!(b["attempts"], 1);
    assert_eq!(b["block_reason"], "artifact missing after the attempt limit");
    assert!(b["receipt"].is_null());
    let bw = b["witnesses"].as_array().expect("contract witnesses");
    assert_eq!(bw.len(), 1);
    assert_eq!(bw[0]["obligation"], "artifact");

    let witnesses = detail["witnesses"].as_array().expect("witnesses array");
    assert_eq!(witnesses.len(), 1);
    assert_eq!(witnesses[0]["contract_id"], "b");
    assert_eq!(witnesses[0]["obligation"], "artifact");
    assert_eq!(witnesses[0]["expected"], "report.md exists");
    assert_eq!(witnesses[0]["actual"], "report.md is missing");
    assert_eq!(witnesses[0]["repro"], "create report.md");
    assert_eq!(
        witnesses[0]["signature"],
        close_core::atelier::witness_signature(
            "artifact",
            "report.md exists",
            "report.md is missing",
            "create report.md"
        )
    );

    let receipts = detail["receipts"].as_array().expect("receipts array");
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["contract_id"], "a");
    assert_eq!(receipts[0]["checks"][0]["passed"], true);

    let mem = detail["memory_proposals"].as_array().expect("memory array");
    assert_eq!(mem.len(), 1);
    assert_eq!(mem[0]["confidence"], "high");
    assert_eq!(mem[0]["text"], "Create the required artifact before finishing a contract.");
    assert_eq!(mem[0]["source_mission"], id.as_str());

    // Every string in the detail payload is bounded.
    let mut max = 0usize;
    max_string_len(&detail, &mut max);
    assert!(max <= 2000, "detail carried a {max}-char string (limit 2000)");
}

#[cfg(unix)]
#[tokio::test]
async fn long_goal_and_answer_are_bounded_in_list_and_detail() {
    let _g = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let t = make_app();
    let long_goal = "G".repeat(400);
    let long_answer = "A".repeat(4000);
    let id = ledger_fixtures::active_mission_with_answer(&long_goal, long_answer);

    let (status, list) = get(&t.app, "/api/atelier/missions", Some(&t.token)).await;
    assert_eq!(status, StatusCode::OK);
    let row = list["missions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == id.as_str())
        .expect("mission row");
    assert_eq!(row["goal"].as_str().unwrap().chars().count(), 200, "list goal is capped at 200 chars");
    assert_eq!(row["status"], "active");
    assert_eq!(row["contracts_total"], 1);
    assert_eq!(row["contracts_landed"], 0);

    let (status, detail) = get(&t.app, &format!("/api/atelier/mission?id={id}"), Some(&t.token)).await;
    assert_eq!(status, StatusCode::OK);
    let detail_goal = detail["goal"].as_str().unwrap();
    assert_eq!(detail_goal, long_goal.as_str(), "detail keeps the full goal under the 2000-char bound");
    assert!(detail_goal.chars().count() <= 2000);
    let answer = detail["contracts"][0]["last_attempt"]["answer"].as_str().unwrap();
    assert_eq!(answer.chars().count(), 1500, "answers are capped at 1500 chars");
    let mut max = 0usize;
    max_string_len(&detail, &mut max);
    assert!(max <= 2000, "a {max}-char string leaked past the 2000-char bound");
    // And the list row itself is bounded too.
    let mut lmax = 0usize;
    max_string_len(&row, &mut lmax);
    assert!(lmax <= 600, "list row carried a {lmax}-char string");
}

#[cfg(unix)]
#[tokio::test]
async fn missions_are_sorted_newest_first() {
    let _g = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let t = make_app();
    let first = ledger_fixtures::active_mission_with_answer("older mission", "done".to_string());
    let second = ledger_fixtures::active_mission_with_answer("newer mission", "done".to_string());
    let (status, list) = get(&t.app, "/api/atelier/missions", Some(&t.token)).await;
    assert_eq!(status, StatusCode::OK);
    let missions = list["missions"].as_array().unwrap();
    let ids: Vec<&str> = missions.iter().filter_map(|m| m["id"].as_str()).collect();
    assert!(ids.contains(&first.as_str()) && ids.contains(&second.as_str()));
    for pair in missions.windows(2) {
        let (a_at, b_at) = (pair[0]["created_at"].as_u64().unwrap(), pair[1]["created_at"].as_u64().unwrap());
        assert!(a_at >= b_at, "created_at must be non-increasing: {a_at} then {b_at}");
        if a_at == b_at {
            assert!(
                pair[0]["id"].as_str().unwrap() >= pair[1]["id"].as_str().unwrap(),
                "equal timestamps break ties by id descending"
            );
        }
    }
    assert_eq!(missions.last().unwrap()["id"].as_str().unwrap(), ids.last().copied().unwrap());
}

#[tokio::test]
async fn unknown_missing_and_traversal_ids_return_404_json() {
    let _g = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let t = make_app();
    for uri in [
        "/api/atelier/mission",
        "/api/atelier/mission?id=",
        "/api/atelier/mission?id=does-not-exist",
        "/api/atelier/mission?id=../../etc/passwd",
        "/api/atelier/mission?id=..%2F..%2Fetc%2Fpasswd",
        "/api/atelier/mission?id=m-../../secret",
        "/api/atelier/mission?id=%2Fetc%2Fpasswd",
    ] {
        let (status, body) = get(&t.app, uri, Some(&t.token)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri} must be 404, got {status}: {body}");
        assert_eq!(body["ok"], false, "{uri} error body: {body}");
        assert!(body["error"].is_string() && !body["error"].as_str().unwrap().is_empty(), "{uri} error body: {body}");
    }
    // The same routes sit behind the existing /api/* bearer-token gate.
    let (status, _) = get(&t.app, "/api/atelier/missions", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "list without a token must be rejected");
    let (status, _) = get(&t.app, "/api/atelier/mission?id=anything", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "detail without a token must be rejected");
}

#[tokio::test]
async fn corrupt_ledger_is_a_500_json_error_and_list_skips_it() {
    let _g = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let t = make_app();
    let broken = format!("m-broken-{}", std::process::id());
    let dir = data_dir().join("atelier").join("missions").join(&broken);
    std::fs::create_dir_all(&dir).unwrap();
    // Corruption BEFORE the tail (line 0 breaks the chain) is a hard ledger
    // error; a torn tail would be repaired by the kernel instead.
    std::fs::write(
        dir.join("events.jsonl"),
        "{\"seq\":0,\"prev\":\"not-genesis\",\"at\":1,\"event\":{\"kind\":\"mission_landed\"},\"hash\":\"bad\"}\n{\"seq\":1,\"prev\":\"bad\",\"at\":2,\"event\":{\"kind\":\"mission_landed\"},\"hash\":\"bad2\"}\n",
    )
    .unwrap();

    let (status, body) = get(&t.app, &format!("/api/atelier/mission?id={broken}"), Some(&t.token)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "corrupt ledger must be a 500 JSON error: {body}");
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"], "ledger_error");
    assert!(body["message"].as_str().unwrap().contains("could not be read"), "{body}");

    // The list stays 200 and simply omits the unreadable mission.
    let (status, list) = get(&t.app, "/api/atelier/missions", Some(&t.token)).await;
    assert_eq!(status, StatusCode::OK, "list must tolerate a corrupt mission: {list}");
    assert_eq!(list["ok"], true);
    let ids: Vec<&str> = list["missions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(!ids.contains(&broken.as_str()), "list must skip the corrupt ledger: {ids:?}");
}
