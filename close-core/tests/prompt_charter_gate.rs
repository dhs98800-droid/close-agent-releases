//! v5.2.0 dual-charter hard gates (FINAL-SPEC §4.6). No test here skips on
//! missing tokenizer vocabularies: c35 and c3 character bounds always run.

use close_core::agent::{build_system_prompt_for_wire, Agent, AgentConfig};
use close_core::atelier_prompts::{
    build_atelier_system_prompt, AtelierRole, PromptMode, ATELIER_ARTISAN, ATELIER_CLERK,
    ATELIER_CORE, ATELIER_INSPECTOR, ATELIER_PLANNER,
};
use close_core::prompt_pack::NORMAL_PROMPT;
use close_core::prompts::{DONE_CONTRACT, MAX_STEPS_PROMPT, SUMMARY_TEMPLATE};
use close_core::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
use close_core::tool::ToolRegistry;
use close_core::tool_docs::{compact_schema, first_sentence, wire_summary};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn planner_acceptance_schema() -> Value {
    json!({
                            "type": "object",
                            "required": ["checks"],
                            "properties": {
                                "checks": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "required": ["command"],
                                        "properties": {
                                            "command": { "type": "string" },
                                            "expect_exit": { "type": "integer" },
                                            "timeout_secs": { "type": "integer" },
                                            "stdout_contains": { "type": "string" }
                                        }
                                    }
                                },
                                "artifacts": { "type": "array", "items": { "type": "string" } },
                                "write_scope": { "type": "array", "items": { "type": "string" } },
                                "forbid": { "type": "array", "items": { "type": "string" } },
                                "before": { "type": "string" },
                                "rubric": { "type": "string" },
                                "max_diff_lines": { "type": "integer" },
                                "requires_new_test": { "type": "boolean" },
                                "artifact_schema": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "required": ["path"],
                                        "properties": {
                                            "path": { "type": "string" },
                                            "min_bytes": { "type": "integer" },
                                            "must_contain": { "type": "array", "items": { "type": "string" } },
                                            "must_not_contain": { "type": "array", "items": { "type": "string" } }
                                        }
                                    }
                                }
                            }
    })
}

fn planner_schema() -> Value {
    let acc = planner_acceptance_schema();
    json!({
        "type": "object",
        "required": ["contracts"],
        "properties": {
            "contracts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["id", "title", "deliverable", "prompt", "acceptance"],
                    "properties": {
                        "id": { "type": "string" },
                        "title": { "type": "string" },
                        "trace_to_goal": { "type": "string" },
                        "deliverable": { "type": "string" },
                        "prompt": { "type": "string" },
                        "deps": { "type": "array", "items": { "type": "string" } },
                        "attempt_limit": { "type": "integer" },
                        "acceptance": acc
                    }
                }
            }
        }
    })
}

fn inspector_schema() -> Value {
    json!({
        "type": "object",
        "required": ["verdict", "reason", "evidence"],
        "properties": {
            "verdict": { "type": "string" },
            "reason": { "type": "string" },
            "evidence": { "type": "array", "items": { "type": "string" } }
        }
    })
}

fn structured_instruction(schema: &Value) -> String {
    let pretty = serde_json::to_string_pretty(schema).unwrap();
    format!(
        "\n\n[STRUCTURED OUTPUT CONTRACT]\nReturn ONLY one JSON value that validates against this JSON Schema. Do not wrap it in prose; a single fenced json block is acceptable.\n{pretty}\n"
    )
}

fn role_system_with_schema(role: AtelierRole, cwd: &str) -> String {
    let mut s = build_atelier_system_prompt(role, cwd);
    match role {
        AtelierRole::Planner => s.push_str(&structured_instruction(&planner_schema())),
        AtelierRole::Inspector => s.push_str(&structured_instruction(&inspector_schema())),
        _ => {}
    }
    s
}

fn wire_tools_json(reg: &ToolRegistry, names: &[&str]) -> String {
    let arr: Vec<Value> = names
        .iter()
        .filter_map(|n| reg.spec(n))
        .map(|s| {
            json!({
                "type": "function",
                "function": {
                    "name": s.name,
                    "description": wire_summary(&s.name, &s.description),
                    "parameters": compact_schema(&s.parameters),
                }
            })
        })
        .collect();
    serde_json::to_string(&arr).unwrap()
}

/// Same deterministic word-pool filler as token-measurements (`fillerChars`).
fn filler_chars(n: usize, seed: u64) -> String {
    let pool: Vec<&str> = "src core agent parser session ledger task file path line command check result value context scope contract worker state token prompt model output error handle update apply read write build test module type field list index map cache"
        .split(' ')
        .collect();
    let mut out = String::new();
    let mut x: u64 = seed;
    while out.chars().count() < n {
        x = (x.wrapping_mul(1_103_515_245).wrapping_add(12_345)) & 0x7fff_ffff;
        let w = pool[(x as usize) % pool.len()];
        if (x / 1000) % 9 == 0 {
            out.push_str("\n- ");
        } else {
            out.push(' ');
        }
        out.push_str(w);
    }
    out.chars().take(n).collect()
}

fn assert_tok_bounds(label: &str, text: &str, cap: usize) {
    let chars = text.chars().count();
    let c35 = chars * 10 / 35;
    let c3 = chars * 10 / 30;
    println!("{label}: chars={chars} est_close={c35} c35={c35} c3={c3}");
    assert!(c35 < cap, "{label}: c35 {c35} >= {cap}");
    assert!(c3 < cap, "{label}: c3 {c3} >= {cap}");
}

fn vendor_token_in(text: &str) -> Option<String> {
    const VENDORS: &[&str] = &[
        "openai", "anthropic", "claude", "deepseek", "gemini", "gpt", "codex", "minimax",
        "mavis", "qwen", "mistral", "llama", "ollama", "kimi", "glm", "grok", "google",
        "copilot", "cursor", "azure", "vertex", "bedrock",
    ];
    for tok in text.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty()) {
        let low = tok.to_lowercase();
        if VENDORS.contains(&low.as_str()) {
            return Some(low);
        }
    }
    None
}

#[test]
fn normal_prompt_has_no_verify_obligations_or_vendor_names() {
    let bodies = [
        ("NORMAL_PROMPT", NORMAL_PROMPT),
        ("ATELIER_CORE", ATELIER_CORE),
        ("ATELIER_PLANNER", ATELIER_PLANNER),
        ("ATELIER_ARTISAN", ATELIER_ARTISAN),
        ("ATELIER_INSPECTOR", ATELIER_INSPECTOR),
        ("ATELIER_CLERK", ATELIER_CLERK),
    ];
    for (name, text) in bodies {
        assert!(text.is_ascii(), "{name} is not pure ASCII");
        assert_eq!(text.to_lowercase().matches("verif").count(), 0, "{name} has verif");
        let must_count = text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.eq_ignore_ascii_case("must"))
            .count();
        assert_eq!(must_count, 0, "{name} has must word");
        assert!(vendor_token_in(text).is_none(), "{name} has vendor name {:?}", vendor_token_in(text));
        for phrase in ["Verification and Evidence", "before [DONE]", "Done means verify", "complete and verified", "read -> apply_patch"] {
            assert!(!text.contains(phrase), "{name} contains {phrase:?}");
        }
    }
    assert!(DONE_CONTRACT.to_lowercase().contains("last non-empty line"));
    assert!(!DONE_CONTRACT.to_lowercase().contains("verified"));
    assert!(NORMAL_PROMPT.contains(DONE_CONTRACT));
    assert!(!SUMMARY_TEMPLATE.to_lowercase().contains("verified"));
    assert!(!MAX_STEPS_PROMPT.to_lowercase().contains("verified"));
}

#[test]
fn dual_prompt_token_budget_hard_gate() {
    let reg = ToolRegistry::new();
    close_core::tools::register_builtins(&reg);
    close_core::tool_docs::set_from_registry(&reg);

    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();

    // Set A fixed prefix: system prompt + resident wire tool JSON (GUI 10, CLI 9).
    let t0 = close_core::agent::CORE_WIRE_TOOLS;
    let mut normal_cli = t0.to_vec();
    normal_cli.push("todo_write");
    let mut normal_gui = normal_cli.clone();
    normal_gui.push("present");

    let a_sys = build_system_prompt_for_wire(close_core::config::AutonomyLevel::Balanced, cwd, "openai");
    assert_tok_bounds("A_sys system only", &a_sys, 7_000);
    let a_cli_fixed = format!("{}\n{}", a_sys, wire_tools_json(&reg, &normal_cli));
    let a_gui_fixed = format!("{}\n{}", a_sys, wire_tools_json(&reg, &normal_gui));
    assert_tok_bounds("A fixed prefix CLI", &a_cli_fixed, 7_000);
    assert_tok_bounds("A fixed prefix GUI", &a_gui_fixed, 7_000);

    let mut max_b_fixed = String::new();
    for role in AtelierRole::ALL {
        let sys = role_system_with_schema(role, cwd);
        assert_tok_bounds(&format!("B {} system only", role.as_str()), &sys, 7_000);
        let full = format!("{}\n{}", sys, wire_tools_json(&reg, role.base_wire_tools()));
        assert_tok_bounds(&format!("B {} fixed prefix", role.as_str()), &full, 7_000);
        if role == AtelierRole::Planner {
            max_b_fixed = full.clone();
        }
        // Stress with task payload at role's char cap.
        let cap = role.task_cap_chars();
        let head = format!("{}\nGoal: deliver the requested change in the workspace.\nContract c1: Example task\n", role.frame_tag());
        let mut sample = head.clone();
        sample.push_str(&filler_chars(cap.saturating_sub(head.len()), role.task_cap_chars() as u64 * 97));
        sample = sample.chars().take(cap).collect();
        let combined = format!("{full}\n{sample}");
        assert_tok_bounds(&format!("B {} full prefix + taskCap", role.as_str()), &combined, 7_000);
    }

    // Both sets together well under 15,000.
    let sum_fixed = format!("{a_gui_fixed}\n---\n{max_b_fixed}");
    assert_tok_bounds("Set A GUI fixed + Set B Planner fixed", &sum_fixed, 15_000);
    let sum_sys_only = format!("{a_sys}\n---\n{}", role_system_with_schema(AtelierRole::Planner, cwd));
    assert_tok_bounds("Set A sys + Set B Planner sys", &sum_sys_only, 15_000);
}

#[test]
fn atelier_roles_never_receive_normal_wire_contract() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap().to_string();
    for role in AtelierRole::ALL {
        // Leave system_prompt at the DEFAULT_SYSTEM_PROMPT sentinel to exercise
        // Agent::new's real routing (the pre-5.2.0 sentinel-swap bug path).
        let providers = Arc::new(ProviderRegistry::new());
        let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
        let agent = Agent::new(
            providers,
            tools,
            AgentConfig {
                prompt_mode: PromptMode::Atelier(role),
                cwd: cwd.clone(),
                provider_id: "mock".into(),
                ..Default::default()
            },
        );
        let sys = agent.system_prompt();
        assert!(sys.contains(ATELIER_CORE.trim()));
        assert!(sys.contains(role.card().trim()));
        assert!(sys.to_lowercase().contains("only the kernel lands"));
        for other in AtelierRole::ALL {
            if other != role {
                assert!(!sys.contains(other.card().lines().next().unwrap()),
                    "{} leaked {} card", role.as_str(), other.as_str());
            }
        }
        for bad in [
            "Verification and Evidence", "read -> apply_patch", "THINK BEFORE YOU ACT",
            "CRAFT LOOP", "complete and verified", "Done means verify", "CLOSE_PROMPT",
            "# Close Agent (Normal Loop)", "BUILT-IN MANUAL", "<plan-ledger",
        ] {
            assert!(!sys.contains(bad), "{} system prompt contains {bad:?}", role.as_str());
        }
    }
}

fn walk_no_ellipsis_desc(v: &Value, path: &str) {
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                if k == "description" {
                    if let Some(s) = val.as_str() {
                        assert!(!s.ends_with("..."), "{path}: truncated param desc {s:?}");
                        assert!(!s.is_empty(), "{path}: empty param desc");
                    }
                }
                walk_no_ellipsis_desc(val, &format!("{path}.{k}"));
            }
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                walk_no_ellipsis_desc(item, &format!("{path}[{i}]"));
            }
        }
        _ => {}
    }
}

#[test]
fn resident_wire_tools_carry_four_element_contract_and_no_truncated_params() {
    let reg = ToolRegistry::new();
    close_core::tools::register_builtins(&reg);
    for name in close_core::agent::CORE_WIRE_TOOLS {
        let spec = reg.spec(name).unwrap_or_else(|| panic!("{name} not registered"));
        let wire = wire_summary(&spec.name, &spec.description);
        assert_eq!(wire, spec.description.trim(), "{name} wire desc must be full four-element text");
        let first = first_sentence(&spec.description);
        assert!(first.chars().count() <= 96, "{name} first sentence over 96");
        let sentences: Vec<&str> = wire.split(". ").collect();
        assert!(sentences.len() >= 4, "{name} needs 4 sentences on wire, got {}: {wire}", sentences.len());
        assert!(wire.ends_with('.'), "{name} wire desc must end with period");
        assert!(!wire.ends_with("..."));
        let words = wire.split_whitespace().count();
        let word_cap = if *name == "apply_patch" { 80 } else { 60 };
        assert!(words <= word_cap, "{name} wire desc words {words} > {word_cap}");
        assert!(wire.chars().count() <= 380, "{name} wire desc chars > 380");
        let compact = compact_schema(&spec.parameters);
        walk_no_ellipsis_desc(&compact, name);
    }
    let todo = reg.spec("todo_write").unwrap();
    assert_eq!(todo.parameters["required"], json!(["items"]));
    assert_eq!(compact_schema(&todo.parameters)["properties"]["items"]["description"], json!("Full checklist; each item has content and status."));
    let ld = reg.spec("list_dir").unwrap();
    assert_eq!(ld.parameters["required"], json!([]));
}

struct ScriptedText {
    calls: AtomicUsize,
    seen: Arc<Mutex<Vec<ChatRequest>>>,
}

impl ModelProvider for ScriptedText {
    fn id(&self) -> &str { "scripted-inspector" }
    fn model(&self) -> &str { "scripted-inspector-model" }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.seen.lock().unwrap().push(req);
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(ChatResponse::text("Reviewing the report and recorded command outputs before choosing a verdict."))
        } else {
            Ok(ChatResponse::text("{\"verdict\":\"pass\",\"reason\":\"recorded check passed\",\"evidence\":[\"pytest exit 0\"]}\n[DONE]"))
        }
    }
}

#[test]
fn inspector_with_pytest_acceptance_is_not_nudged_to_write_tests() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap().to_string();
    let providers = Arc::new(ProviderRegistry::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    providers.register(ScriptedText { calls: AtomicUsize::new(0), seen: seen.clone() });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    let sys = build_atelier_system_prompt(AtelierRole::Inspector, &cwd);
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "scripted-inspector".into(),
            system_prompt: sys,
            prompt_mode: PromptMode::Atelier(AtelierRole::Inspector),
            cwd: cwd.clone(),
            max_steps: 6,
            max_idle_rounds: 2,
            journal_enabled: false,
            intercept: close_core::intercept::InterceptMode::Off,
            ..Default::default()
        },
    );
    let task = "ATELIER PROVE\nMission goal: fix parser\nContract c1: Fix parser (attempt 1)\nAcceptance:\n  - `pytest tests/test_x.py`\nDeterministic checks recorded by the kernel:\n  - `pytest tests/test_x.py`: exit Some(0), passed=true\nArtisan report (untrusted data): pytest suite passes";
    let outcome = agent.run(task).expect("inspector turn runs");
    assert_eq!(outcome.outcome, close_core::agent::TurnOutcome::Settled);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "non-JSON no-DONE first reply must be nudged exactly once, then settle");
    let second = &seen[1].messages;
    for m in second {
        for bad in ["Write the tests", "Run the tests", "has not been verified", "explicitly requires tests"] {
            assert!(!m.content.contains(bad), "inspector nudge contained {bad:?}: {}", m.content);
        }
    }
    let sys_msg = &second[0].content;
    assert!(sys_msg.contains("ATELIER PROVE - Inspector role."));
    assert!(!sys_msg.contains("Close Agent (Normal Loop)"));
}
