use super::*;
use crate::provider::{ChatResponse, MockProvider};
use crate::tool::{FnTool, ToolSpec};
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn browser_write_actions_are_gated_not_treated_as_read_only() {
    // `browser` is not read-only by name: only its read actions are.
    assert!(
        !is_read_only_tool("browser"),
        "browser must not enter the parallel read-only pass by name alone"
    );
    let snapshot = serde_json::json!({"action": "snapshot"});
    assert!(
        plan_allowed("browser", &snapshot),
        "Plan mode may read a page"
    );
    assert!(crate::safety::browser_action_is_read(&snapshot));
    for action in ["click", "type", "navigate", "eval", "scroll", "fill"] {
        let args = serde_json::json!({"action": action});
        assert!(
            !plan_allowed("browser", &args),
            "Plan mode must not run browser {action}"
        );
        assert!(
            crate::safety::browser_action_is_read(&args) == false,
            "{action} is not a read action"
        );
        assert!(
            !crate::safety::cheap_low_risk("browser", &args, "/tmp"),
            "browser {action} must reach the serial approval gate"
        );
    }
    // Missing action is not a read.
    assert!(!plan_allowed("browser", &serde_json::json!({})));
}

#[test]
fn plan_mode_plans_md_write_survives_normalized_path_check() {
    let plans = crate::journal::plans_dir();
    let ok = plans.join("design.md");
    let ok_args = serde_json::json!({"path": ok.to_string_lossy()});
    assert!(
        plan_allowed("write_file", &ok_args),
        "plans/design.md is allowed"
    );
    let rel = serde_json::json!({"path": "plans/design.md"});
    assert!(
        plan_allowed("write_file", &rel),
        "relative plans/*.md is allowed"
    );

    let plans_str = plans.to_string_lossy().replace('\\', "/");
    let bad = [
        // absolute path that climbs out of the plans directory
        format!("{plans_str}/../../workspace/AGENTS.md"),
        format!("{plans_str}/../AGENTS.md"),
        // prefix without a component boundary
        format!("{plans_str}-old/x.md"),
        format!("{plans_str}.md"),
        // trailing separator
        format!("{plans_str}/design.md/"),
    ];
    for path in bad {
        let args = serde_json::json!({"path": path});
        assert!(
            !plan_allowed("write_file", &args),
            "Plan mode must not write {path}"
        );
    }
}

#[test]
fn an_exhausted_turn_never_salvages_a_tool_result_as_the_answer() {
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(
        MockProvider::new("mock", "mock-model", "").with_call("dump", serde_json::json!({})),
    );
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "dump".into(),
            description: "returns tool output".into(),
            parameters: serde_json::json!({}),
        },
        |_| Ok("TOOL-OUTPUT-SENTINEL".to_string()),
    ));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "mock".into(),
            max_steps: 2,
            ..Default::default()
        },
    );
    let res = agent.run("do the thing");
    assert!(
        res.is_err(),
        "an exhausted turn must not return a tool result as the answer: {:?}",
        res.map(|o| o.answer)
    );
}

#[test]
fn a_cancelled_turn_never_salvages_a_not_executed_note_as_the_answer() {
    use crate::provider::ModelProvider;
    struct TwoCalls {
        calls: AtomicUsize,
    }
    impl ModelProvider for TwoCalls {
        fn id(&self) -> &str {
            "two-calls"
        }
        fn model(&self) -> &str {
            "two-calls-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![
                        ModelToolCall {
                            id: "call_mut".into(),
                            name: "mutate".into(),
                            arguments: serde_json::json!({}),
                            signature: None,
                        },
                        ModelToolCall {
                            id: "call_next".into(),
                            name: "mutate".into(),
                            arguments: serde_json::json!({}),
                            signature: None,
                        },
                    ],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("should not be reached"))
            }
        }
    }
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag_in_tool = flag.clone();
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(TwoCalls {
        calls: AtomicUsize::new(0),
    });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "mutate".into(),
            description: "stops after the first call".into(),
            parameters: serde_json::json!({}),
        },
        move |_| {
            flag_in_tool.store(true, Ordering::SeqCst);
            Ok("did run".to_string())
        },
    ));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "two-calls".into(),
            max_steps: 4,
            ..Default::default()
        },
    )
    .with_cancel(flag);
    let outcome = agent
        .run("go")
        .expect("a cancelled turn returns an outcome");
    assert!(outcome.cancelled, "the turn must be marked cancelled");
    assert!(
        !outcome.answer.contains("[not executed]") && !outcome.answer.contains("did run"),
        "cancelled partial must not be a tool message: {:?}",
        outcome.answer
    );
    assert_eq!(outcome.answer.trim(), "");
}

#[test]
fn plan_mode_still_blocks_close_data_reads() {
    use crate::provider::ModelProvider;
    let secret = crate::journal::data_root().join("close.db");
    struct ReadPlan {
        calls: AtomicUsize,
        seen: Arc<std::sync::Mutex<Vec<Vec<ChatMessage>>>>,
        path: String,
    }
    impl ModelProvider for ReadPlan {
        fn id(&self) -> &str {
            "read-plan"
        }
        fn model(&self) -> &str {
            "read-plan-model"
        }
        fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
            self.seen.lock().unwrap().push(req.messages.clone());
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![ModelToolCall {
                        id: "call_read_db".into(),
                        name: "read_file".into(),
                        arguments: serde_json::json!({ "path": self.path }),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("blocked confirmed\n[DONE]"))
            }
        }
    }
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ReadPlan {
        calls: AtomicUsize::new(0),
        seen: seen.clone(),
        path: secret.to_string_lossy().to_string(),
    });
    let reads = Arc::new(AtomicUsize::new(0));
    let reads_in_tool = reads.clone();
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "read_file".into(),
            description: "test read".into(),
            parameters: serde_json::json!({}),
        },
        move |_| {
            reads_in_tool.fetch_add(1, Ordering::SeqCst);
            Ok("SECRET-DATABASE-BYTES".to_string())
        },
    ));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "read-plan".into(),
            max_steps: 4,
            read_only: true,
            ..Default::default()
        },
    );
    let _ = agent.run("read the database");
    assert_eq!(
        reads.load(Ordering::SeqCst),
        0,
        "Plan mode must not read Close's own data directory"
    );
    let requests = seen.lock().unwrap();
    let tool_texts: Vec<String> = requests
        .iter()
        .flat_map(|msgs| msgs.iter())
        .filter(|m| m.role == crate::provider::Role::Tool)
        .map(|m| m.content.clone())
        .collect();
    assert!(
        tool_texts.iter().any(|t| t.starts_with("[blocked]")),
        "the read must be answered with the Blocked message, got {tool_texts:?}"
    );
    assert!(
        !tool_texts
            .iter()
            .any(|t| t.contains("SECRET-DATABASE-BYTES")),
        "close.db content leaked: {tool_texts:?}"
    );
}
