use super::*;
use close_core::atelier::{
    list_mission_ids, open_mission, Budget, CheckResult, Contract, LandReceipt, MemoryProposal,
    MissionState, Witness,
};

// v5.1.0 (Atelier P1/P5): the mission view API.
//
// Two read-only routes over the Atelier ledger under `<data_root>/atelier`:
//   GET /api/atelier/missions          -> { ok, missions: [...] }  (newest first)
//   GET /api/atelier/mission?id=<id>   -> { ok, id, goal, contracts, ... }
//
// Everything is derived from the kernel's public projection (`open_mission`)
// so the GUI never re-implements ledger rules. Every string is bounded before
// it leaves the server: a ledger is model-authored text and the browser must
// never receive an unbounded blob.

/// Max chars for a mission goal in the list (cards stay one line).
const LIST_GOAL_MAX: usize = 200;
/// Max chars for any general string field.
const STR_MAX: usize = 2000;
/// Max chars for a stored artisan answer.
const ANSWER_MAX: usize = 1500;
/// Max chars for a workspace path.
const WORKSPACE_MAX: usize = 500;
/// Hard caps so one pathological ledger cannot blow up the payload.
const MISSIONS_CAP: usize = 200;
const CONTRACTS_CAP: usize = 64;
const WITNESSES_CAP: usize = 128;
const RECEIPTS_CAP: usize = 64;
const MEMORY_CAP: usize = 32;
const LIST_STR_CAP: usize = 64;

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Bound `s` to at most `max` Unicode scalar values, appending an ellipsis
/// when it was cut. Never splits a multi-byte character.
fn clip(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

/// Bound each item and the list length of a string vector.
fn clip_vec(items: &[String], max_items: usize, max_chars: usize) -> Vec<String> {
    items
        .iter()
        .take(max_items)
        .map(|s| clip(s, max_chars))
        .collect()
}

fn budget_json(b: &Budget) -> serde_json::Value {
    serde_json::json!({
        "max_tokens": b.max_tokens,
        "wall_secs": b.wall_secs,
        "max_checks": b.max_checks,
    })
}

fn contract_status<'a>(state: &'a MissionState, id: &str) -> &'a str {
    state.contract_status.get(id).map(String::as_str).unwrap_or("")
}

fn contracts_landed(state: &MissionState) -> usize {
    state
        .order
        .iter()
        .filter(|id| contract_status(state, id) == "landed")
        .count()
}

fn contracts_blocked(state: &MissionState) -> usize {
    state
        .order
        .iter()
        .filter(|id| contract_status(state, id) == "blocked")
        .count()
}

fn witnesses_total(state: &MissionState) -> usize {
    state.witnesses.values().map(Vec::len).sum()
}

fn witness_json(w: &Witness) -> serde_json::Value {
    serde_json::json!({
        "contract_id": clip(&w.contract_id, 128),
        "attempt": w.attempt,
        "obligation": clip(&w.obligation, STR_MAX),
        "expected": clip(&w.expected, STR_MAX),
        "actual": clip(&w.actual, STR_MAX),
        "repro": clip(&w.repro, STR_MAX),
        "signature": clip(&w.signature, 128),
        "evidence_refs": clip_vec(&w.evidence_refs, 16, 400),
    })
}

fn check_summary_json(c: &CheckResult) -> serde_json::Value {
    serde_json::json!({
        "command": clip(&c.command, STR_MAX),
        "passed": c.passed,
        "exit_code": c.exit_code,
        "expected_exit": c.expected_exit,
        "timed_out": c.timed_out,
        "duration_ms": c.duration_ms,
    })
}

fn receipt_json(r: &LandReceipt) -> serde_json::Value {
    serde_json::json!({
        "contract_id": clip(&r.contract_id, 128),
        "title": clip(&r.title, 300),
        "deliverable": clip(&r.deliverable, 400),
        "changed_files": clip_vec(&r.changed_files, LIST_STR_CAP, 400),
        "checks": r.checks.iter().take(32).map(check_summary_json).collect::<Vec<_>>(),
        "artifacts": clip_vec(
            &r.artifacts.iter().map(|a| a.path.clone()).collect::<Vec<_>>(),
            32,
            400,
        ),
        "attempts": r.attempts,
        "at": r.at,
    })
}

/// One list row: everything a mission card needs, nothing heavy.
fn summary_json(state: &MissionState) -> serde_json::Value {
    serde_json::json!({
        "id": clip(&state.mission_id, 128),
        "goal": clip(&state.goal, LIST_GOAL_MAX),
        "workspace": clip(&state.workspace, WORKSPACE_MAX),
        "created_at": state.created_at,
        "status": clip(&state.status, 32),
        "contracts_total": state.order.len(),
        "contracts_landed": contracts_landed(state),
        "contracts_blocked": contracts_blocked(state),
        "witnesses": witnesses_total(state),
        "tokens_used": state.tokens_used,
        "budget": budget_json(&state.budget),
        "event_count": state.events,
        "elapsed_secs": now_secs().saturating_sub(state.created_at),
    })
}

fn contract_json(state: &MissionState, id: &str, c: &Contract) -> serde_json::Value {
    let status = contract_status(state, id);
    let witnesses = state.witnesses.get(id).map(Vec::as_slice).unwrap_or(&[]);
    let witness_list: Vec<serde_json::Value> =
        witnesses.iter().take(WITNESSES_CAP).map(witness_json).collect();
    let last_attempt = state.last_attempt.get(id).map(|a| {
        serde_json::json!({
            "status": clip(&a.status, 64),
            "answer": clip(&a.answer, ANSWER_MAX),
            "tokens": a.tokens,
            "at": a.at,
        })
    });
    let receipt = state.receipts.get(id).map(receipt_json);
    let inspector = state.inspector.get(id).map(|v| {
        serde_json::json!({
            "verdict": clip(&v.verdict, 64),
            "reason": clip(&v.reason, STR_MAX),
            "independent": v.independent,
            "model": clip(&v.model, 120),
        })
    });
    let block_reason = state.blocks.get(id).map(|r| clip(r, STR_MAX));
    serde_json::json!({
        "id": clip(&c.id, 128),
        "title": clip(&c.title, 300),
        "parent": c.parent.as_deref().map(|p| clip(p, 128)),
        "revision": c.revision,
        "status": clip(status, 32),
        "deps": clip_vec(&c.deps, 16, 128),
        "deliverable": clip(&c.deliverable, LIST_STR_CAP),
        "attempts": state.attempts.get(id).copied().unwrap_or(0),
        "attempt_limit": c.attempt_limit,
        "acceptance": {
            "checks": c.acceptance.checks.len(),
            "artifacts": c.acceptance.artifacts.len(),
            "write_scope": clip_vec(&c.acceptance.write_scope, 16, 200),
            "forbid": clip_vec(&c.acceptance.forbid, 16, 200),
            "rubric": clip(&c.acceptance.rubric, STR_MAX),
            "before": clip(&c.acceptance.before, 16),
        },
        "last_attempt": last_attempt,
        "witnesses": witness_list,
        "witness_count": witnesses.len(),
        "receipt": receipt,
        "inspector": inspector,
        "block_reason": block_reason,
    })
}

fn memory_json(m: &MemoryProposal) -> serde_json::Value {
    serde_json::json!({
        "text": clip(&m.text, STR_MAX),
        "confidence": clip(&m.confidence, 64),
        "source_mission": clip(&m.source_mission, 128),
        "created_at": m.created_at,
        "evidence_refs": clip_vec(&m.evidence_refs, 16, 400),
    })
}

/// One mission's full view: header, budget, contract cards, witnesses,
/// receipts and memory proposals. Events are summarised by `event_count`
/// only; the raw ledger is never sent to the browser.
fn detail_json(state: &MissionState) -> serde_json::Value {
    let contracts: Vec<serde_json::Value> = state
        .order
        .iter()
        .take(CONTRACTS_CAP)
        .filter_map(|id| state.contracts.get(id).map(|c| contract_json(state, id, c)))
        .collect();
    let mut witnesses: Vec<serde_json::Value> = Vec::new();
    for id in &state.order {
        for w in state.witnesses.get(id).map(Vec::as_slice).unwrap_or(&[]) {
            if witnesses.len() >= WITNESSES_CAP {
                break;
            }
            witnesses.push(witness_json(w));
        }
        if witnesses.len() >= WITNESSES_CAP {
            break;
        }
    }
    let receipts: Vec<serde_json::Value> = state
        .order
        .iter()
        .filter_map(|id| state.receipts.get(id))
        .take(RECEIPTS_CAP)
        .map(receipt_json)
        .collect();
    let memory: Vec<serde_json::Value> = state
        .memory_proposals
        .iter()
        .take(MEMORY_CAP)
        .map(memory_json)
        .collect();
    serde_json::json!({
        "id": clip(&state.mission_id, 128),
        "goal": clip(&state.goal, STR_MAX),
        "workspace": clip(&state.workspace, WORKSPACE_MAX),
        "created_at": state.created_at,
        "status": clip(&state.status, 32),
        "budget": budget_json(&state.budget),
        "tokens_used": state.tokens_used,
        "checks_run": state.checks_run,
        "event_count": state.events,
        "elapsed_secs": now_secs().saturating_sub(state.created_at),
        "contracts_total": state.order.len(),
        "contracts_landed": contracts_landed(state),
        "contracts_blocked": contracts_blocked(state),
        "contracts": contracts,
        "witnesses": witnesses,
        "witnesses_total": witnesses_total(state),
        "receipts": receipts,
        "memory_proposals": memory,
    })
}

/// v5.1.0: GET /api/atelier/missions — the Atelier mission list, newest first.
pub(super) async fn api_atelier_missions() -> Response {
    let mut rows: Vec<(u64, String, serde_json::Value)> = Vec::new();
    // Only ids the atelier root itself enumerates are ever opened; a ledger
    // that cannot be read (corrupt, empty) is skipped here instead of failing
    // the whole list — the detail route reports it as a 500.
    for id in list_mission_ids() {
        if let Ok((_, _, state)) = open_mission(&id) {
            rows.push((state.created_at, state.mission_id.clone(), summary_json(&state)));
        }
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let missions: Vec<serde_json::Value> =
        rows.into_iter().take(MISSIONS_CAP).map(|r| r.2).collect();
    Json(serde_json::json!({ "ok": true, "missions": missions })).into_response()
}

/// v5.1.0: GET /api/atelier/mission?id=<id> — one mission's full view.
pub(super) async fn api_atelier_mission(Query(params): Query<HashMap<String, String>>) -> Response {
    let Some(id) = params
        .get("id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return error_response(StatusCode::NOT_FOUND, "mission_not_found", "mission not found");
    };
    // The id must be one the atelier root lists: a query value is never joined
    // into a path, so `..` / separators can only ever be a 404.
    if !list_mission_ids().iter().any(|m| m == id) {
        return error_response(StatusCode::NOT_FOUND, "mission_not_found", "mission not found");
    }
    match open_mission(id) {
        Ok((_, _, state)) => {
            let mut body = detail_json(&state);
            if let Some(obj) = body.as_object_mut() {
                obj.insert("ok".to_string(), serde_json::Value::Bool(true));
            }
            Json(body).into_response()
        }
        Err(e) => {
            tracing::warn!(mission = %id, error = %e, "atelier mission ledger unreadable");
            let msg = clip(&format!("mission ledger could not be read: {e}"), 300);
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "ledger_error", &msg)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use close_core::atelier::{Acceptance, AttemptRecord, Check, Evidence, InspectorVerdict};
    use std::collections::{BTreeMap, BTreeSet};

    fn contract(id: &str) -> Contract {
        Contract {
            id: id.to_string(),
            mission_id: "m-1".to_string(),
            parent: None,
            revision: 0,
            title: format!("Contract {id}"),
            trace_to_goal: "goal".to_string(),
            deliverable: format!("{id}.txt"),
            prompt: "do it".to_string(),
            acceptance: Acceptance {
                checks: vec![Check {
                    command: "true".to_string(),
                    expect_exit: 0,
                    timeout_secs: 5,
                    stdout_contains: String::new(),
                }],
                artifacts: vec![format!("{id}.txt")],
                write_scope: vec!["src/*".to_string()],
                forbid: vec!["secret/*".to_string()],
                before: "fail".to_string(),
                rubric: "clear and correct".to_string(),
                ..Default::default()
            },
            deps: vec![],
            attempt_limit: 3,
            caused_by: None,
            ..Default::default()
        }
    }

    fn witness(contract_id: &str) -> Witness {
        Witness {
            contract_id: contract_id.to_string(),
            attempt: 1,
            obligation: "check".to_string(),
            expected: "exit 0".to_string(),
            actual: "exit 1".to_string(),
            repro: "run the check".to_string(),
            evidence_refs: vec!["check:true".to_string()],
            signature: "sig-1".to_string(),
        }
    }

    fn state_with(n_contracts: usize, n_witnesses: usize) -> MissionState {
        let mut contracts = BTreeMap::new();
        let mut contract_status = BTreeMap::new();
        let mut order = Vec::new();
        for i in 0..n_contracts {
            let id = format!("c{i}");
            contracts.insert(id.clone(), contract(&id));
            contract_status.insert(id.clone(), if i == 0 { "landed".to_string() } else { "blocked".to_string() });
            order.push(id);
        }
        let mut witnesses = BTreeMap::new();
        let mut ws = Vec::new();
        for _ in 0..n_witnesses {
            ws.push(witness("c1"));
        }
        witnesses.insert("c1".to_string(), ws);
        let mut last_attempt = BTreeMap::new();
        last_attempt.insert(
            "c1".to_string(),
            AttemptRecord {
                contract_id: "c1".to_string(),
                attempt: 1,
                session_id: "s1".to_string(),
                status: "done".to_string(),
                answer: "a".repeat(5000),
                model: "test".to_string(),
                tokens: 42,
                at: 1,
            },
        );
        let mut receipts = BTreeMap::new();
        receipts.insert(
            "c0".to_string(),
            LandReceipt {
                mission_id: "m-1".to_string(),
                contract_id: "c0".to_string(),
                title: "Contract c0".to_string(),
                deliverable: "c0.txt".to_string(),
                changed_files: vec!["c0.txt".to_string()],
                checks: vec![CheckResult {
                    command: "true".to_string(),
                    exit_code: Some(0),
                    expected_exit: 0,
                    passed: true,
                    timed_out: false,
                    duration_ms: 3,
                    stdout_tail: String::new(),
                    stderr_tail: String::new(),
                }],
                artifacts: vec![Evidence {
                    kind: "artifact".to_string(),
                    path: "c0.txt".to_string(),
                    sha256: "deadbeef".to_string(),
                    bytes: 5,
                    note: String::new(),
                }],
                attempts: 1,
                at: 2,
                risk_tier: String::new(),
            },
        );
        let mut inspector = BTreeMap::new();
        inspector.insert(
            "c0".to_string(),
            InspectorVerdict {
                verdict: "pass".to_string(),
                reason: "looks right".to_string(),
                evidence: vec![],
                model: "test".to_string(),
                independent: true,
            },
        );
        let mut blocks = BTreeMap::new();
        blocks.insert("c1".to_string(), "r".repeat(4000));
        MissionState {
            mission_id: "m-1".to_string(),
            goal: "g".repeat(4000),
            workspace: "/tmp/ws".to_string(),
            created_at: 100,
            budget: Budget { max_tokens: 1000, wall_secs: 60, max_checks: 10, contract_max_tokens: 0 },
            order,
            contracts,
            contract_status,
            lease: BTreeMap::new(),
            attempts: BTreeMap::new(),
            lease_seq: BTreeMap::new(),
            last_attempt,
            witnesses,
            witness_sigs: BTreeMap::<String, BTreeSet<String>>::new(),
            inspector,
            receipts,
            blocks,
            children: BTreeMap::new(),
            tokens_used: 42,
            checks_run: 1,
            memory_proposals: vec![MemoryProposal {
                text: "t".repeat(4000),
                evidence_refs: vec![],
                confidence: "high".to_string(),
                source_mission: "m-1".to_string(),
                created_at: 100,
                provenance: String::new(),
                supersedes: String::new(),
            }],
            status: "blocked".to_string(),
            events: 9,
            ..Default::default()
        }
    }

    fn max_string_len(v: &serde_json::Value, max: &mut usize) {
        match v {
            serde_json::Value::String(s) => *max = (*max).max(s.chars().count()),
            serde_json::Value::Array(items) => items.iter().for_each(|i| max_string_len(i, max)),
            serde_json::Value::Object(map) => map.values().for_each(|i| max_string_len(i, max)),
            _ => {}
        }
    }

    #[test]
    fn clip_bounds_by_chars_and_keeps_multibyte_intact() {
        assert_eq!(clip("hello", 10), "hello");
        assert_eq!(clip("hello", 5), "hello");
        assert_eq!(clip("hello world", 5).chars().count(), 5);
        assert!(clip("hello world", 5).ends_with('\u{2026}'));
        let cjk = "\u{4efb}\u{52a1}".repeat(50);
        let cut = clip(&cjk, 11);
        assert_eq!(cut.chars().count(), 11);
        assert!(cut.ends_with('\u{2026}'));
    }

    #[test]
    fn summary_json_carries_list_fields_and_bounds_the_goal() {
        let st = state_with(2, 3);
        let v = summary_json(&st);
        assert_eq!(v["id"], "m-1");
        assert_eq!(v["status"], "blocked");
        assert_eq!(v["contracts_total"], 2);
        assert_eq!(v["contracts_landed"], 1);
        assert_eq!(v["contracts_blocked"], 1);
        assert_eq!(v["witnesses"], 3);
        assert_eq!(v["tokens_used"], 42);
        assert_eq!(v["event_count"], 9);
        assert_eq!(v["budget"]["max_tokens"], 1000);
        assert_eq!(v["budget"]["wall_secs"], 60);
        assert_eq!(v["budget"]["max_checks"], 10);
        assert_eq!(v["goal"].as_str().unwrap().chars().count(), LIST_GOAL_MAX);
    }

    #[test]
    fn detail_json_bounds_strings_and_caps_lists() {
        let st = state_with(80, 200);
        let v = detail_json(&st);
        assert_eq!(v["id"], "m-1");
        assert_eq!(v["checks_run"], 1);
        assert_eq!(v["contracts"].as_array().unwrap().len(), CONTRACTS_CAP);
        assert_eq!(v["witnesses"].as_array().unwrap().len(), WITNESSES_CAP);
        assert_eq!(v["witnesses_total"], 200);
        assert_eq!(v["receipts"].as_array().unwrap().len(), 1);
        assert_eq!(v["receipts"][0]["checks"][0]["passed"], true);
        assert_eq!(v["memory_proposals"][0]["confidence"], "high");
        let answer = v["contracts"][1]["last_attempt"]["answer"].as_str().unwrap();
        assert_eq!(answer.chars().count(), ANSWER_MAX);
        let mut max = 0usize;
        max_string_len(&v, &mut max);
        assert!(max <= STR_MAX, "a string exceeded the {STR_MAX}-char bound: {max}");
        // Contract card fields the UI renders.
        let c0 = &v["contracts"][0];
        assert_eq!(c0["status"], "landed");
        assert_eq!(c0["receipt"]["changed_files"][0], "c0.txt");
        assert_eq!(c0["receipt"]["checks"][0]["command"], "true");
        assert_eq!(c0["inspector"]["verdict"], "pass");
        assert_eq!(c0["acceptance"]["checks"], 1);
        assert_eq!(c0["acceptance"]["artifacts"], 1);
        assert_eq!(c0["acceptance"]["write_scope"][0], "src/*");
        assert_eq!(c0["acceptance"]["forbid"][0], "secret/*");
        assert_eq!(c0["acceptance"]["rubric"], "clear and correct");
        let c1 = &v["contracts"][1];
        assert_eq!(c1["status"], "blocked");
        assert_eq!(c1["block_reason"].as_str().unwrap().chars().count(), STR_MAX);
        assert_eq!(c1["witnesses"].as_array().unwrap().len(), WITNESSES_CAP);
        assert_eq!(c1["witness_count"], 200);
        assert_eq!(c1["witnesses"][0]["obligation"], "check");
        assert_eq!(c1["witnesses"][0]["signature"], "sig-1");
    }

    #[test]
    fn empty_state_serialises_without_null_crashes() {
        let st = MissionState::default();
        let v = detail_json(&st);
        assert_eq!(v["contracts"].as_array().unwrap().len(), 0);
        assert_eq!(v["witnesses"].as_array().unwrap().len(), 0);
        let s = summary_json(&st);
        assert_eq!(s["contracts_total"], 0);
        assert_eq!(s["witnesses"], 0);
    }
}
