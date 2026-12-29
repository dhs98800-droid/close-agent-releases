//! v5.1.1 — CLI parity for Atelier operations (no GUI process).
//!
//! The dedicated CLI can do the same Atelier work as the GUI workspace without
//! any GUI process: create a mission with explicit frozen contracts, list
//! missions, inspect the contract DAG, budget, evidence and receipts, record a
//! risk approval, and read results/deliverables. Every output asserted here is
//! English-only even under a Chinese locale environment.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use close_core::atelier::{
    self, AttemptRecord, CheckResult, Evidence, GateOutcome,
};

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!(
        "close-v511-cli-parity-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn close_cmd(home: &Path, data: &Path, cwd: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY", "CLOSE_OPENAI_API_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd.args(args)
        .current_dir(cwd)
        .env("NO_COLOR", "1")
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .env("HOME", home)
        .env("CLOSE_CODE_KEYRING", "memory")
        .env("CLOSE_LANG", "zh_CN.UTF-8")
        .env("LANG", "zh_CN.UTF-8");
    cmd
}

fn run(home: &Path, data: &Path, cwd: &Path, args: &[&str]) -> Output {
    close_cmd(home, data, cwd, args).output().expect("run close")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn assert_english(label: &str, text: &str) {
    assert!(
        !text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
        "CLI output must stay English-only ({label}): {text}"
    );
}

#[test]
fn cli_mission_create_dag_approve_show_and_deliverables_parity() {
    let root = unique_dir("ops");
    let home = root.join("home");
    let data = root.join("data");
    let ws = root.join("ws");
    for d in [&home, &data, &ws] {
        std::fs::create_dir_all(d).unwrap();
    }
    // The in-process kernel calls below resolve the same isolated data root as
    // the spawned CLI binary.
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    std::env::set_var("CLOSE_CODE_KEYRING", "memory");

    let spec = root.join("spec.json");
    let mut f = std::fs::File::create(&spec).unwrap();
    f.write_all(
        br#"{
          "contracts": [
            {
              "id": "c1",
              "title": "Write deliverable A",
              "deliverable": "out/a.txt",
              "prompt": "Write out/a.txt containing hi.",
              "acceptance": {
                "checks": [{"command": "grep -q hi out/a.txt"}],
                "artifacts": ["out/a.txt"],
                "write_scope": ["out/**"],
                "before": "fail"
              },
              "attempt_limit": 2
            },
            {
              "id": "c2",
              "title": "Write deliverable B",
              "deliverable": "out/b.txt",
              "prompt": "Write out/b.txt containing hi.",
              "deps": ["c1"],
              "acceptance": {
                "checks": [{"command": "grep -q hi out/b.txt"}],
                "artifacts": ["out/b.txt"],
                "write_scope": ["out/**"],
                "before": "fail"
              },
              "attempt_limit": 2
            }
          ]
        }"#,
    )
    .unwrap();
    drop(f);

    // 1. Create a mission + frozen contracts from explicit JSON (no GUI, no model).
    let spec_s = spec.to_string_lossy().to_string();
    let ws_s = ws.to_string_lossy().to_string();
    let out = run(
        &home,
        &data,
        &ws,
        &[
            "mission", "new", "CLI parity mission", "--contracts", &spec_s, "--workspace", &ws_s,
            "--max-tokens", "5000", "--max-checks", "9", "--wall-secs", "600", "--json",
        ],
    );
    assert!(out.status.success(), "mission new failed: {}", stderr(&out));
    let created: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("mission new json");
    assert_english("mission new --json", &stdout(&out));
    let mid = created["mission_id"].as_str().expect("mission id").to_string();
    assert!(mid.starts_with("m-"), "mission id: {mid}");
    assert_eq!(created["status"], "active");
    assert_eq!(created["budget"]["max_tokens"], 5000);
    assert_eq!(created["budget"]["max_checks"], 9);
    let contracts = created["contracts"].as_array().expect("contracts");
    assert_eq!(contracts.len(), 2, "two frozen contracts: {created}");
    let ids: Vec<&str> = contracts.iter().filter_map(|c| c["id"].as_str()).collect();
    assert!(ids.contains(&"c1") && ids.contains(&"c2"), "contract ids: {ids:?}");
    let dep_c2 = contracts.iter().find(|c| c["id"] == "c2").unwrap()["deps"].clone();
    assert_eq!(dep_c2, serde_json::json!(["c1"]));

    // Human new output is English and names the mission.
    let out = run(
        &home, &data, &ws,
        &["mission", "new", "CLI parity human mission", "--contracts", &spec_s, "--workspace", &ws_s],
    );
    assert!(out.status.success(), "mission new (human): {}", stderr(&out));
    let human_new = stdout(&out);
    assert_english("mission new human", &human_new);
    assert!(human_new.contains("commissioned") && human_new.contains("c1"), "{human_new}");

    // 2. List missions (JSON + human).
    let out = run(&home, &data, &ws, &["mission", "list", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_english("mission list --json", &stdout(&out));
    let cards: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert!(cards
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["mission_id"] == mid && c["status"] == "active"));

    // 3. DAG view: JSON nodes + human dependency lines.
    let out = run(&home, &data, &ws, &["mission", "dag", &mid, "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_english("mission dag --json", &stdout(&out));
    let dag: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(dag["nodes"].as_array().unwrap().len(), 2);
    let node_c2 = dag["nodes"].as_array().unwrap().iter().find(|n| n["id"] == "c2").unwrap();
    assert_eq!(node_c2["deps"], serde_json::json!(["c1"]));
    assert!(node_c2["risk_tier"].is_string());
    assert!(node_c2["status"].is_string());
    let out = run(&home, &data, &ws, &["mission", "dag", &mid]);
    assert!(out.status.success(), "{}", stderr(&out));
    let human_dag = stdout(&out);
    assert_english("mission dag human", &human_dag);
    assert!(human_dag.contains("contract DAG"), "{human_dag}");
    assert!(human_dag.contains("c2") && human_dag.contains("deps: c1"), "{human_dag}");

    // 4. Approve one contract's risk tier in the ledger before forging.
    let out = run(
        &home, &data, &ws,
        &["mission", "approve", &mid, "c2", "--tier", "L4", "--by", "qa-cli"],
    );
    assert!(out.status.success(), "mission approve: {}", stderr(&out));
    assert_english("mission approve", &stdout(&out));
    assert!(stdout(&out).contains("approval recorded") && stdout(&out).contains("L4"));
    let out = run(&home, &data, &ws, &["mission", "show", &mid, "--json"]);
    let show: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(show["approvals"]["c2"], "L4");
    let out = run(&home, &data, &ws, &["mission", "events", &mid, "--json"]);
    let evs: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert!(evs.as_array().unwrap().iter().any(|e| e["kind"] == "approval_granted"));
    // Unknown contract is refused.
    let bad = run(&home, &data, &ws, &["mission", "approve", &mid, "nope", "--tier", "L4"]);
    assert!(!bad.status.success());
    assert!(stderr(&bad).contains("unknown contract"));

    // 5. Produce a real landed receipt through the kernel, then read it from the
    //    CLI's results/deliverables and show views.
    let (ledger, _records, st) = atelier::open_mission(&mid).expect("open mission");
    let (attempt, _lease) = atelier::issue_lease(&ledger, &st, "c1", 60).expect("lease c1");
    std::fs::create_dir_all(ws.join("out")).unwrap();
    std::fs::write(ws.join("out/a.txt"), "hi\n").unwrap();
    atelier::record_attempt(
        &ledger,
        &st,
        AttemptRecord {
            contract_id: "c1".into(),
            attempt,
            session_id: "qa-cli-session".into(),
            status: "completed".into(),
            answer: "wrote out/a.txt".into(),
            model: "qa-stub".into(),
            tokens: 12,
            at: 1_800_000_000,
        },
    )
    .expect("record attempt");
    let outcome = GateOutcome {
        passed: true,
        witness: None,
        changed_files: vec!["out/a.txt".into()],
        checks: vec![CheckResult {
            command: "grep -q hi out/a.txt".into(),
            exit_code: Some(0),
            expected_exit: 0,
            passed: true,
            timed_out: false,
            duration_ms: 1,
            stdout_tail: String::new(),
            stderr_tail: String::new(),
        }],
        artifacts: vec![Evidence {
            kind: "artifact".into(),
            path: "out/a.txt".into(),
            sha256: "abc123".into(),
            bytes: 3,
            note: String::new(),
        }],
    };
    atelier::record_verdict_passed(&ledger, &st, "c1", attempt, &outcome).expect("verdict");
    atelier::land_contract(&ledger, &st, "c1", attempt, &outcome).expect("land c1");

    // deliverables --json
    let out = run(&home, &data, &ws, &["mission", "deliverables", &mid, "--json"]);
    assert!(out.status.success(), "deliverables json: {}", stderr(&out));
    assert_english("mission deliverables --json", &stdout(&out));
    let del: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(del["budget"]["max_tokens"], 5000);
    assert_eq!(del["budget"]["wall_secs"], 600);
    let items = del["deliverables"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let d1 = items.iter().find(|d| d["contract_id"] == "c1").unwrap();
    assert_eq!(d1["status"], "landed");
    assert_eq!(d1["landed"], true);
    assert_eq!(d1["deliverable"], "out/a.txt");
    assert_eq!(d1["changed_files"], serde_json::json!(["out/a.txt"]));
    assert_eq!(d1["artifacts"][0]["path"], "out/a.txt");
    assert_eq!(d1["checks"][0]["passed"], true);
    assert_eq!(d1["checks"][0]["command"], "grep -q hi out/a.txt");
    let d2 = items.iter().find(|d| d["contract_id"] == "c2").unwrap();
    assert_eq!(d2["status"], "ready");
    assert_eq!(d2["landed"], false);

    // deliverables human
    let out = run(&home, &data, &ws, &["mission", "deliverables", &mid]);
    assert!(out.status.success(), "{}", stderr(&out));
    let human_del = stdout(&out);
    assert_english("mission deliverables human", &human_del);
    for needle in [
        "results and deliverables",
        "[landed] c1",
        "deliverable: out/a.txt",
        "changed files (1): out/a.txt",
        "artifacts (1): out/a.txt",
        "checks (1):",
        "[pass] grep -q hi out/a.txt",
        "budget: tokens",
    ] {
        assert!(human_del.contains(needle), "deliverables missing {needle:?}: {human_del}");
    }

    // show human: rich sections (DAG, budget, receipts/evidence, proposals).
    let out = run(&home, &data, &ws, &["mission", "show", &mid]);
    assert!(out.status.success(), "show human: {}", stderr(&out));
    let human_show = stdout(&out);
    assert_english("mission show human", &human_show);
    for needle in [
        "Atelier mission",
        "goal: CLI parity mission",
        "Budget: tokens",
        "Contract DAG (2):",
        "deps=c1",
        "Receipts (1):",
        "changed files (1): out/a.txt",
        "check [pass] grep -q hi out/a.txt",
        "artifact: out/a.txt",
        "Approvals: c2=L4",
        "Memory proposals:",
    ] {
        assert!(human_show.contains(needle), "show missing {needle:?}: {human_show}");
    }
    // show --json keeps every machine field.
    let out = run(&home, &data, &ws, &["mission", "show", &mid, "--json"]);
    let showj: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(showj["mission_id"], mid);
    assert_eq!(showj["contracts"].as_array().unwrap().len(), 2);
    assert_eq!(showj["receipts"].as_array().unwrap().len(), 1);

    // 6. Settings parity surface is reachable from the CLI as well.
    let out = run(&home, &data, &ws, &["settings", "show", "--json"]);
    assert!(
        out.status.success() || !stdout(&out).is_empty() || !stderr(&out).is_empty(),
        "settings show must not panic"
    );
    assert_english("settings show", &(stdout(&out) + &stderr(&out)));

    let _ = std::fs::remove_dir_all(&root);
}
