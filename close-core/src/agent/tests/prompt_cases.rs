use super::*;

#[test]
fn core_wire_tools_all_exist_in_the_registry() {
    let reg = crate::tool::ToolRegistry::new();
    crate::tools::register_builtins(&reg);
    let names: Vec<String> = reg.specs().into_iter().map(|s| s.name).collect();
    for t in CORE_WIRE_TOOLS {
        assert!(
            names.iter().any(|n| n == t),
            "CORE_WIRE_TOOLS lists `{t}`, which is not a registered tool"
        );
    }
    // The whole point of search mode is that the core set is much smaller
    // than the registry; if it ever grows to everything, the saving is gone.
    assert!(
        CORE_WIRE_TOOLS.len() < names.len(),
        "core set ({}) must stay smaller than the registry ({})",
        CORE_WIRE_TOOLS.len(),
        names.len()
    );
    // `tool_help` must always be reachable, or the long tail is unreachable.
    assert!(CORE_WIRE_TOOLS.contains(&"tool_help"));
}

/// v1.0.68 — "Stop does nothing" regression test.
///
/// A per-session Stop sets the AGENT's own cancel token (the GUI hands the
/// session-kernel token to the agent). Before v1.0.68 nothing on the
/// task's thread could observe that token except the agent loop itself, so
/// the model kept streaming its whole answer and the Stop button appeared
/// dead. The agent now publishes the token under its task id, which lets
/// every polling layer (model stream, long-running tools) see the Stop.
#[test]
fn stop_during_model_stream_ends_the_turn_promptly() {
    struct SlowStream;
    impl ModelProvider for SlowStream {
        fn id(&self) -> &str {
            "slow-stream"
        }
        fn model(&self) -> &str {
            "slow-stream-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            unreachable!("chat_stream_live is overridden")
        }
        fn chat_stream_live(
            &self,
            _req: ChatRequest,
            on_chunk: &mut dyn FnMut(&crate::provider::StreamChunk),
        ) -> anyhow::Result<()> {
            // Emit a token every 50ms for up to 30s — but bail out the
            // moment this task's cancel token is set.
            for _ in 0..600 {
                if crate::process_registry::is_task_cancel_requested() {
                    return Ok(());
                }
                on_chunk(&crate::provider::StreamChunk::text("tok "));
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Ok(())
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(SlowStream);
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "slow-stream".into(),
            task_id: "stop-regression-task".into(),
            max_steps: 3,
            ..Default::default()
        },
    )
    .with_cancel(flag.clone());

    let handle = std::thread::spawn(move || agent.run("keep talking to me"));
    std::thread::sleep(std::time::Duration::from_millis(300));
    // The user hits Stop: the GUI flips the agent's token.
    flag.store(true, std::sync::atomic::Ordering::Relaxed);

    let started = std::time::Instant::now();
    let outcome = handle.join().expect("agent thread").expect("agent run");
    let elapsed = started.elapsed();
    assert!(
        outcome.cancelled,
        "the turn must end as cancelled, not as a normal answer"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "Stop must abort the in-flight stream promptly, took {elapsed:?}"
    );
}

#[test]
fn build_system_prompt_states_the_real_build_version() {
    let p = build_system_prompt(crate::config::AutonomyLevel::Balanced, ".");
    assert!(
        p.contains(&format!("Close Agent v{}", crate::CORE_VERSION)),
        "the prompt must state the real build version so the agent never reports a stale one"
    );
    assert!(
        !p.contains("v1.0.61"),
        "no stale version may leak into the prompt"
    );
}

#[test]
fn build_system_prompt_injects_agents_md_project_memory() {
    // Project memory (AGENTS.md): build_system_prompt must surface the file
    // as advisory project conventions, marked lowest-priority.
    let dir = std::env::temp_dir().join(format!(
        "close_agents_md_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("AGENTS.md"),
        "Project rules: run `make test`, never edit generated/.",
    )
    .unwrap();
    let p = build_system_prompt(
        crate::config::AutonomyLevel::Balanced,
        &dir.to_string_lossy(),
    );
    assert!(
        p.contains("PROJECT CONVENTIONS"),
        "must tag project conventions"
    );
    assert!(p.contains("make test"), "must include AGENTS.md content");
    assert!(
        p.contains("advisory"),
        "must mark as advisory (lowest priority)"
    );
    // No AGENTS.md → no injection.
    let empty = build_system_prompt(
        crate::config::AutonomyLevel::Balanced,
        "/tmp/does-not-exist",
    );
    assert!(
        !empty.contains("PROJECT CONVENTIONS"),
        "no AGENTS.md must inject nothing"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn no_memory_scope_injects_nothing_into_the_prompt() {
    // The whole-prompt byte comparison lives in tests/v110_prompt_pack.rs (its
    // own process). In-process it would be flaky: `manual::manual_rendered()`
    // reflects a global tool registry that other tests in this binary fill in
    // concurrently, so two builds can legitimately differ in the manual alone.
    // What this test pins is the memory half: an absent or empty scope pushes
    // an empty string, i.e. adds exactly zero bytes.
    let cwd = "/tmp/close-agent-no-memory-fixture";
    set_active_memory_store(None);
    assert_eq!(project_memory_section(cwd), "", "no store means no section");
    let without_store = build_system_prompt(crate::config::AutonomyLevel::Balanced, cwd);
    assert!(
        !without_store.contains("<project-memory"),
        "no store must inject nothing at all"
    );

    // A store holding memory for ANOTHER project must not add a byte either.
    let (dir, store) = memory_fixture();
    remember(
        store.as_ref(),
        "/some/other/project",
        "other",
        "not this project",
    );
    set_active_memory_store(Some(std::sync::Arc::clone(&store)));
    assert_eq!(
        project_memory_section(cwd),
        "",
        "an empty project scope renders an empty section"
    );
    let with_empty_scope = build_system_prompt(crate::config::AutonomyLevel::Balanced, cwd);
    assert!(!with_empty_scope.contains("<project-memory"));
    set_active_memory_store(None);

    // Contrast: the SAME store with an entry for this cwd does inject, so the
    // empty results above are evidence, not an unreachable branch.
    remember(store.as_ref(), cwd, "here", "this project has memory");
    set_active_memory_store(Some(std::sync::Arc::clone(&store)));
    assert!(project_memory_section(cwd).contains("this project has memory"));
    set_active_memory_store(None);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn project_memory_is_injected_inside_the_boundary_tags() {
    let (dir, store) = memory_fixture();
    let cwd = dir.to_string_lossy().to_string();
    remember(
        store.as_ref(),
        &cwd,
        "ci",
        "CI runs cargo nextest, not cargo test.",
    );
    remember(
        store.as_ref(),
        &cwd,
        "style",
        "Prefer small, reviewable diffs.",
    );
    set_active_memory_store(Some(std::sync::Arc::clone(&store)));
    let prompt = build_system_prompt(crate::config::AutonomyLevel::Balanced, &cwd);
    set_active_memory_store(None);
    std::fs::remove_dir_all(&dir).ok();

    let scope = crate::memory_store::MemoryScope::Project { root: cwd.clone() }.key();
    assert!(
        prompt.contains(&format!("<project-memory scope=\"{scope}\">")),
        "the block must open with an explicit boundary"
    );
    assert!(prompt.contains("</project-memory>"), "and close explicitly");
    assert!(
        prompt.contains("CI runs cargo nextest"),
        "the fact must reach the prompt"
    );
    assert!(prompt.contains("Prefer small, reviewable diffs."));
    let open = prompt.find("<project-memory").unwrap();
    let close = prompt.find("</project-memory>").unwrap();
    let fact = prompt.find("CI runs cargo nextest").unwrap();
    assert!(
        open < fact && fact < close,
        "facts must sit INSIDE the boundary"
    );
    assert!(
        memory_prompt_body(&prompt).chars().count() <= MEMORY_PROMPT_MAX_CHARS,
        "the injected body must stay within the cap"
    );
}

#[test]
fn a_huge_memory_entry_is_capped_at_800_characters() {
    let (dir, store) = memory_fixture();
    let cwd = dir.to_string_lossy().to_string();
    remember(store.as_ref(), &cwd, "bulk", &"x".repeat(5_000));
    let section = project_memory_section_with(&cwd, store.as_ref());
    std::fs::remove_dir_all(&dir).ok();

    let body = memory_prompt_body(&section);
    assert!(body.chars().count() <= MEMORY_PROMPT_MAX_CHARS);
    assert!(body.contains('…'), "the cut entry must be marked as cut");
    assert_eq!(MEMORY_PROMPT_MAX_CHARS, 800);
}

#[test]
fn a_failing_memory_render_degrades_to_no_section() {
    let err = crate::memory_store::MemoryError::Invalid("boom".to_string());
    assert_eq!(
        memory_section_from(Err(err), "project:/x"),
        "",
        "a store failure must produce no block, not a broken one"
    );

    // And the prompt build itself never fails because of it.
    set_active_memory_store(None);
    let cwd = "/tmp/close-agent-memory-degrade";
    let prompt = build_system_prompt(crate::config::AutonomyLevel::Balanced, cwd);
    assert!(!prompt.contains("<project-memory"));
    assert!(prompt.contains("Close Agent v"));
}

#[test]
fn prompt_segment_accounting_runs_without_panicking() {
    let segments = [
        crate::context_manager::PromptSegment::new(
            crate::context_manager::SegmentKind::System,
            "contract",
        ),
        crate::context_manager::PromptSegment::new(
            crate::context_manager::SegmentKind::Memory,
            "<project-memory scope=\"project:/x\">\n- fact\n</project-memory>\n",
        ),
        crate::context_manager::PromptSegment::new(
            crate::context_manager::SegmentKind::RepoMap,
            "src/lib.rs: fn main",
        ),
    ];
    log_prompt_segments(&segments);
    let report = crate::context_manager::report(&segments, PROMPT_ACCOUNTING_BUDGET_TOKENS);
    assert_eq!(
        report.total(),
        segments.iter().map(|s| s.tokens()).sum::<usize>(),
        "the logged total must be the sum of the segments"
    );
    assert_eq!(report.segments().len(), 3);
}

#[test]
fn accounting_an_empty_prompt_is_all_zero() {
    log_prompt_segments(&[]);
    let report = crate::context_manager::report(&[], PROMPT_ACCOUNTING_BUDGET_TOKENS);
    assert_eq!(report.total(), 0);
    assert!(report.segments().is_empty());
    // An empty text is a legal segment, not a panic.
    log_prompt_segments(&[crate::context_manager::PromptSegment::new(
        crate::context_manager::SegmentKind::System,
        "",
    )]);
}

#[test]
fn chinese_memory_is_truncated_on_a_character_boundary() {
    let (dir, store) = memory_fixture();
    let cwd = dir.to_string_lossy().to_string();
    // 21 chars per repeat x 80 = 1,680 chars: well past the 800-char cap.
    let long = "这是一个很长的中文记忆条目，用来测试截断".repeat(80);
    remember(store.as_ref(), &cwd, "zh", &long);
    let section = project_memory_section_with(&cwd, store.as_ref());
    std::fs::remove_dir_all(&dir).ok();

    assert!(section.starts_with("<project-memory scope="));
    assert!(section.ends_with("</project-memory>\n"));
    let body = memory_prompt_body(&section);
    assert!(body.chars().count() <= MEMORY_PROMPT_MAX_CHARS);
    assert!(body.contains('…'), "the truncation must be visible");
    assert!(
        !body.contains('\u{FFFD}'),
        "a multi-byte character must never be split"
    );
}

#[test]
fn system_prompt_discourages_python_first() {
    // v1.0.59: the tool-choice discipline must steer the model away from
    // reaching for python_exec for file/command work.
    let p = build_system_prompt(
        crate::config::AutonomyLevel::Balanced,
        "/tmp/does-not-exist",
    );
    assert!(p.contains("TOOL CHOICE"), "tool-choice block missing");
    assert!(
        p.contains("Python is the LAST resort"),
        "python-overuse rule missing"
    );
    assert!(p.contains("read_file") && p.contains("write_file") && p.contains("run_shell"));
}

#[test]
fn system_prompt_injects_autonomy_and_system_dirs() {
    // P16: prompt now carries the self-discipline contract + high-risk table
    // + do-not-touch dirs (no more autonomy confirm policy).
    let p = build_system_prompt(crate::config::AutonomyLevel::Balanced, "/tmp/work");
    assert!(
        p.contains("ask_user"),
        "must mention ask_user for high-risk ops"
    );
    assert!(p.contains("HIGH-RISK"), "must inject the high-risk table");
    assert!(p.contains("close_journal"), "must warn about system dir");
    assert!(p.contains("close_trash"), "must warn about system dir");
    assert!(
        p.contains("before running a task"),
        "must carry the self-discipline contract"
    );
    assert!(
        p.contains("ACT-FIRST"),
        "must carry the act-first discipline"
    );
    assert!(
        p.contains("NEVER fabricate completion"),
        "must carry the no-fabrication rule"
    );
}

#[test]
fn thinking_comes_before_the_first_action() {
    // v1.0.107: the depth-of-thought gate must be present AND ordered before
    // the act-first block, otherwise a weak model reads "a plan alone is not
    // work" as "do not think" and starts writing files to find the design.
    let p = build_system_prompt(crate::config::AutonomyLevel::Balanced, "/tmp/work");
    let think = p
        .find("THINK BEFORE YOU ACT")
        .expect("think-first block missing");
    let act = p
        .find("ACT-FIRST DISCIPLINE")
        .expect("act-first block missing");
    assert!(think < act, "think-first must precede act-first");
    assert!(p.contains("not ready to act"), "the gate must be stated");
    assert!(
        p.contains("act at once, no ceremony"),
        "small work must stay fast — the block must not slow trivial turns"
    );
}

#[test]
fn prompt_is_short_goal_contract() {
    // P15 task 5: the default prompt must be a short goal contract — no
    // micromanagement rules/markers.
    for banned in [
        "[REFLECT]",
        "[STEP_DONE]",
        "MILESTONES",
        "bridging sentence",
        "RULES FOR TOOL USE",
        "SELF-EVOLUTION",
    ] {
        assert!(
            !DEFAULT_SYSTEM_PROMPT.contains(banned),
            "contract must not contain '{}'",
            banned
        );
    }
    for required in ["Close Agent", "Permission contract", "ask_user", "verify"] {
        assert!(
            DEFAULT_SYSTEM_PROMPT.contains(required),
            "contract missing '{}'",
            required
        );
    }
    // Short: the contract is a handful of sentences (well under the prior
    // ~4.5KB rule-heavy prompt — P20 disciplines still keep it compact).
    assert!(
        DEFAULT_SYSTEM_PROMPT.len() < 3200,
        "contract should be short ({} bytes)",
        DEFAULT_SYSTEM_PROMPT.len()
    );
}

/// v1.0.87: tools emit a PATH since v1.0.80, not a base64 block. These pin
/// the extraction that makes a fresh screenshot visible to the model again.
#[test]
fn system_prompt_does_not_promise_a_viewer_that_no_longer_exists() {
    // 1.0.86 deleted the click-to-enlarge overlay but the prompt kept telling
    // the model every image "is clickable and opens the built-in viewer", so
    // it instructed users to click things that do nothing.
    assert!(
        !TOOL_CHOICE_PROMPT.contains("clickable and opens"),
        "stale viewer claim came back into the prompt"
    );
    assert!(
        TOOL_CHOICE_PROMPT.contains("no click-to-enlarge overlay"),
        "the prompt should state plainly that nothing opens on click"
    );
}

#[test]
fn full_mode_sends_every_tool() {
    let all = registry_of(&["read_file", "browser", "git_diff"]);
    let out = select_wire_specs(all.clone(), &Default::default(), "full", 200_000);
    assert_eq!(out.len(), all.len(), "full mode must not drop tools");
}

#[test]
fn search_mode_sends_lookup_plus_loaded_only() {
    let all = registry_of(&[
        "tool_help",
        "read_file",
        "browser",
        "git_diff",
        "cargo_exec",
    ]);
    let mut loaded = std::collections::HashSet::new();
    loaded.insert("browser".to_string());
    let names: Vec<String> = select_wire_specs(all, &loaded, "search", 200_000)
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, vec!["browser".to_string(), "tool_help".to_string()]);
    // Tools the model has not looked up stay off the wire, which is the
    // whole point: their schemas are no longer paid for every turn.
    assert!(!names.contains(&"read_file".to_string()));
    assert!(!names.contains(&"cargo_exec".to_string()));
    assert!(!names.contains(&"git_diff".to_string()));
}

#[test]
fn search_mode_always_keeps_the_lookup_tool() {
    let all = registry_of(&["tool_help", "read_file", "browser"]);
    let names: Vec<String> = select_wire_specs(all, &Default::default(), "search", 200_000)
        .into_iter()
        .map(|s| s.name)
        .collect();
    // Without tool_help on the wire the model could never load anything.
    assert!(names.contains(&"tool_help".to_string()));
}

#[test]
fn auto_mode_uses_the_index_for_any_registry_size() {
    // v1.0.128: one schema (`tool_help`) is the policy for SMALL registries
    // too. The manual index is the map; a 4-tool registry saves nothing by
    // sending schemas but still loses the complete purpose list.
    let all = registry_of(&["tool_help", "read_file", "browser", "git_diff"]);
    let out = select_wire_specs(all, &Default::default(), "auto", 200_000);
    let names: Vec<String> = out.into_iter().map(|s| s.name).collect();
    assert_eq!(names, vec!["tool_help".to_string()]);
}

#[test]
fn a_large_registry_still_ships_only_the_lookup_tool() {
    // v1.0.128: the old 48-tool threshold is gone. 60 tools must still ship
    // one schema; the complete index is in the system prompt.
    // v1.0.129 (1.0.128 review B2): build the big registry from the REAL
    // built-ins plus synthetic long-tail names. The old version used only
    // synthetic tool_00…, which never intersect the core set, so growing
    // CORE_WIRE_TOOLS back to 19 stayed green.
    let reg = crate::tool::ToolRegistry::new();
    crate::tools::register_builtins(&reg);
    let mut all = reg.specs();
    all.extend((0..60).map(|i| fake_spec(&format!("tool_{i:02}"))));
    let out = select_wire_specs(all, &Default::default(), "auto", 200_000);
    let got: Vec<&str> = out.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        got,
        vec!["tool_help"],
        "a registry of real + synthetic tools must still ship ONE schema"
    );
}

#[test]
fn the_workspace_tools_are_in_the_index_not_on_the_wire() {
    // v1.0.128 reverses 1.0.112: the workspace tools no longer pay a schema
    // per step. They must still be discoverable in the complete index, and
    // reachable through `tool_help`.
    let reg = crate::tool::ToolRegistry::new();
    crate::tools::register_builtins(&reg);
    let all = reg.specs();
    let out = select_wire_specs(all, &Default::default(), "auto", 200_000);
    for name in ["workspace_open", "workspace_act", "workspace_read"] {
        assert!(
            !out.iter().any(|s| s.name == name),
            "`{name}` must NOT ride the wire in 1.0.128"
        );
        assert!(
            crate::tool_docs::tool_index_or_default().contains(name),
            "`{name}` must be listed in the manual index"
        );
        assert!(
            !CORE_WIRE_TOOLS.contains(&name),
            "`{name}` must not be a core wire tool"
        );
    }
    assert!(
        out.len() < crate::tools::BUILTIN_TOOL_NAMES.len(),
        "the wire must stay the short list"
    );
}

#[test]
fn every_core_tool_exists_in_the_registry() {
    // A typo here would silently remove a tool from every search-mode
    // request instead of failing loudly.
    let reg = crate::tool::ToolRegistry::new();
    crate::tools::register_builtins(&reg);
    let have: Vec<String> = reg.specs().into_iter().map(|s| s.name).collect();
    for want in CORE_WIRE_TOOLS {
        assert!(
            have.iter().any(|h| h == want),
            "core tool `{want}` is not registered"
        );
    }
}

#[test]
fn wire_selection_is_byte_stable_for_the_cache_prefix() {
    let all = registry_of(&[
        "read_file",
        "browser",
        "git_diff",
        "cargo_exec",
        "web_search",
    ]);
    let mut loaded = std::collections::HashSet::new();
    loaded.insert("git_diff".to_string());
    loaded.insert("browser".to_string());
    let a: Vec<String> = select_wire_specs(all.clone(), &loaded, "search", 200_000)
        .into_iter()
        .map(|s| s.name)
        .collect();
    let b: Vec<String> = select_wire_specs(all, &loaded, "search", 200_000)
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(a, b, "unstable order would defeat provider prompt caching");
    let mut sorted = a.clone();
    sorted.sort();
    assert_eq!(a, sorted);
}

#[test]
fn system_prompt_never_asks_the_model_to_capture_a_screen_it_cannot_capture() {
    // v1.0.92 made `screenshot` attach-only: there is no capture mode at all.
    // The prompt nonetheless kept saying "When you verify a UI, capture it and
    // show it" - an instruction the model physically cannot follow, so it would
    // burn turns retrying a tool call that is now an error.
    assert!(
        TOOL_CHOICE_PROMPT.contains("Screen capture is disabled"),
        "the prompt must state that capture is unavailable"
    );
    for forbidden in [
        "capture it and show",
        "calling screenshot",
        "take a screenshot",
    ] {
        assert!(
            !TOOL_CHOICE_PROMPT.contains(forbidden),
            "the prompt still asks for a screen capture it cannot perform: {forbidden:?}"
        );
    }
}
