//! v3.2 external sub-agent providers end-to-end against the in-crate mock CLI:
//! stream-json, app-server, acp and agent-sdk success, limit, failure, timeout and
//! permission-policy paths.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use close_core::external_agent::{
    self, ExternalAgentRequest, ExternalProvider, PermissionPolicy,
};

fn mock() -> String {
    env!("CARGO_BIN_EXE_close-subagent-mock").to_string()
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "close-v32-ext-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Case {
    provider: ExternalProvider,
    args: Vec<String>,
    scenario: &'static str,
    prompt: &'static str,
}

fn run(case: Case, policy: PermissionPolicy, timeout: Option<Duration>, dir: &std::path::Path) -> (external_agent::ExternalAgentResult, String) {
    let record = dir.join("record.txt");
    let _ = std::fs::remove_file(&record);
    let mut env = BTreeMap::new();
    env.insert("CLOSE_SUBAGENT_MOCK_SCENARIO".into(), case.scenario.to_string());
    env.insert("CLOSE_SUBAGENT_MOCK_RECORD".into(), record.display().to_string());
    let req = ExternalAgentRequest {
        provider: case.provider,
        prompt: case.prompt.to_string(),
        cwd: dir.display().to_string(),
        model: Some("mock-model".into()),
        permission_mode: None,
        permission_policy: policy,
        program: Some(mock()),
        args: case.args,
        env,
        timeout,
        profile: Some("test-profile".into()),
    };
    let result = external_agent::run_external(&req);
    let recorded = std::fs::read_to_string(&record).unwrap_or_default();
    (result, recorded)
}

#[test]
fn stream_json_provider_streams_success_and_classifies_limit_and_failure() {
    let dir = temp_dir("stream-json");
    let (ok, record) = run(
        Case { provider: ExternalProvider::StreamJson, args: Vec::new(), scenario: "ok", prompt: "say hi" },
        PermissionPolicy::Reject,
        Some(Duration::from_secs(10)),
        &dir,
    );
    assert!(ok.ok, "{ok:?}");
    assert_eq!(ok.output, "stream-json:say hi");
    assert_eq!(ok.stop_reason, "completed");
    assert!(ok.events >= 2);
    assert!(record.contains("--output-format stream-json"), "{record}");
    assert!(record.contains("--permission-mode dontAsk"), "{record}");
    assert!(record.contains("--model mock-model"), "{record}");
    assert!(record.contains("prompt:say hi"), "{record}");

    let (limit, _) = run(
        Case { provider: ExternalProvider::StreamJson, args: Vec::new(), scenario: "limit", prompt: "go" },
        PermissionPolicy::Reject,
        Some(Duration::from_secs(10)),
        &dir,
    );
    assert!(!limit.ok);
    assert_eq!(limit.stop_reason, "max-turns");
    let diag = limit.diagnostic.unwrap();
    assert!(diag.contains("product: Stream JSON CLI"), "{diag}");
    assert!(diag.contains("category: limit"), "{diag}");

    let (fail, _) = run(
        Case { provider: ExternalProvider::StreamJson, args: Vec::new(), scenario: "fail", prompt: "go" },
        PermissionPolicy::Reject,
        Some(Duration::from_secs(10)),
        &dir,
    );
    assert!(!fail.ok);
    let diag = fail.diagnostic.unwrap();
    assert!(diag.contains("category: product-error"), "{diag}");

    let (timeout, _) = run(
        Case { provider: ExternalProvider::StreamJson, args: Vec::new(), scenario: "hang", prompt: "go" },
        PermissionPolicy::Reject,
        Some(Duration::from_millis(400)),
        &dir,
    );
    assert!(!timeout.ok);
    assert_eq!(timeout.stop_reason, "timeout", "{timeout:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn app_server_provider_drives_app_server_jsonrpc() {
    let dir = temp_dir("app-server");
    let (ok, record) = run(
        Case { provider: ExternalProvider::AppServer, args: Vec::new(), scenario: "ok", prompt: "fix it" },
        PermissionPolicy::Reject,
        Some(Duration::from_secs(10)),
        &dir,
    );
    assert!(ok.ok, "{ok:?}");
    assert_eq!(ok.output, "app-server:fix it");
    assert_eq!(ok.stop_reason, "completed");
    assert!(record.contains("argv:app-server --stdio"), "{record}");
    assert!(record.contains("\"method\":\"initialize\""), "{record}");
    assert!(record.contains("\"method\":\"thread/start\""), "{record}");
    assert!(record.contains("\"method\":\"turn/start\""), "{record}");
    assert!(record.contains("\"model\":\"mock-model\""), "{record}");

    let (fail, _) = run(
        Case { provider: ExternalProvider::AppServer, args: Vec::new(), scenario: "fail", prompt: "go" },
        PermissionPolicy::Reject,
        Some(Duration::from_secs(10)),
        &dir,
    );
    assert!(!fail.ok);
    let diag = fail.diagnostic.unwrap();
    assert!(diag.contains("product: App Server"), "{diag}");
    assert!(diag.contains("category: product-error"), "{diag}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn acp_provider_handles_session_updates_and_permission_policy() {
    let dir = temp_dir("acp");
    let (ok, record) = run(
        Case { provider: ExternalProvider::Acp, args: vec!["acp".into()], scenario: "ok", prompt: "edit file" },
        PermissionPolicy::Reject,
        Some(Duration::from_secs(10)),
        &dir,
    );
    assert!(ok.ok, "{ok:?}");
    assert_eq!(ok.output, "acp:edit file");
    assert_eq!(ok.stop_reason, "completed");
    assert!(record.contains("\"method\":\"session/new\""), "{record}");
    assert!(record.contains("\"protocolVersion\":1"), "{record}");

    // Permission allow selects the allow option.
    let (allowed, record) = run(
        Case { provider: ExternalProvider::Acp, args: vec!["acp".into()], scenario: "permission", prompt: "run tool" },
        PermissionPolicy::Allow,
        Some(Duration::from_secs(10)),
        &dir,
    );
    assert!(allowed.ok, "{allowed:?}");
    assert!(record.contains("\"id\":100"), "{record}");
    assert!(record.contains("\"optionId\":\"allow-1\""), "{record}");
    assert!(!record.contains("\"optionId\":\"reject-1\""), "{record}");

    // Permission reject selects the reject option.
    let (denied, record) = run(
        Case { provider: ExternalProvider::Acp, args: vec!["acp".into()], scenario: "permission", prompt: "run tool" },
        PermissionPolicy::Reject,
        Some(Duration::from_secs(10)),
        &dir,
    );
    assert!(denied.ok);
    assert!(record.contains("\"optionId\":\"reject-1\""), "{record}");

    // Refusal terminal maps to stop_reason refusal.
    let (refused, _) = run(
        Case { provider: ExternalProvider::Acp, args: vec!["acp".into()], scenario: "refuse", prompt: "no" },
        PermissionPolicy::Reject,
        Some(Duration::from_secs(10)),
        &dir,
    );
    assert!(!refused.ok);
    assert_eq!(refused.stop_reason, "refusal");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn agent_sdk_provider_runs_handshake_deltas_and_maps_terminals() {
    let dir = temp_dir("agent-sdk");
    let (ok, record) = run(
        Case { provider: ExternalProvider::AgentSdk, args: vec!["agent-sdk".into()], scenario: "ok", prompt: "hello agent-sdk" },
        PermissionPolicy::Reject,
        Some(Duration::from_secs(10)),
        &dir,
    );
    assert!(ok.ok, "{ok:?}");
    assert_eq!(ok.output, "agent-sdk:hello agent-sdk");
    assert_eq!(ok.stop_reason, "completed");
    assert!(record.contains("\"profile\":\"test-profile\""), "{record}");
    assert!(record.contains("\"method\":\"session/prompt\""), "{record}");

    let (limit, _) = run(
        Case { provider: ExternalProvider::AgentSdk, args: vec!["agent-sdk".into()], scenario: "limit", prompt: "go" },
        PermissionPolicy::Reject,
        Some(Duration::from_secs(10)),
        &dir,
    );
    assert!(!limit.ok);
    assert_eq!(limit.stop_reason, "max-turns");

    let (fail, _) = run(
        Case { provider: ExternalProvider::AgentSdk, args: vec!["agent-sdk".into()], scenario: "fail", prompt: "go" },
        PermissionPolicy::Reject,
        Some(Duration::from_secs(10)),
        &dir,
    );
    assert!(!fail.ok);
    assert!(fail.diagnostic.unwrap().contains("product: Agent SDK"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn catalog_and_availability_cover_every_provider() {
    let names: Vec<String> = external_agent::catalog().into_iter().map(|p| p.name).collect();
    assert_eq!(names, vec!["spawn", "fork", "stream-json", "app-server", "acp", "agent-sdk"]);
    let req = ExternalAgentRequest { program: Some(mock()), ..Default::default() };
    let _ = req;
    assert!(std::path::Path::new(&mock()).is_file());
}
