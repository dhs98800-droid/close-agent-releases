//! v3.0 R10-C2: a REAL provider, 50+ steps, through compaction, still answering.
//!
//! The unit suites above prove the loop works against scripted providers. What
//! they cannot prove is the thing the round was opened for: that a long turn
//! which CROSSES a compaction can still say where it is and what it touched.
//!
//! This test is `#[ignore]` on purpose: it talks to whatever provider the user
//! has configured in `~/.close-code/config.toml` (a real endpoint, a real key,
//! real money). Run it explicitly:
//!
//!     CLOSE_LIVE_PROFILE=deepseek-flash cargo test -p close-core \
//!       --test v300_r10_live_long_turn -- --ignored --nocapture
//!
//! It writes only into a temp directory, and never prints the key.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use close_core::agent::{Agent, AgentConfig};
use close_core::config::Config;
use close_core::provider::ProviderRegistry;
use close_core::providers::build_provider;
use close_core::tool::ToolRegistry;
use close_core::tools::register_builtins;
use parking_lot::RwLock;

const FILES: usize = 55;

#[test]
#[ignore = "live: talks to the real provider configured in ~/.close-code/config.toml"]
fn fifty_five_steps_across_a_compaction_still_answer_where_it_is() {
    let cfg = Config::load_auto();
    let want = std::env::var("CLOSE_LIVE_PROFILE").unwrap_or_else(|_| "deepseek-flash".into());
    let prof = cfg
        .profiles
        .iter()
        .find(|p| p.name == want)
        .unwrap_or_else(|| {
            panic!(
                "no [[profiles]] entry named {want:?} in the user config; set CLOSE_LIVE_PROFILE \
                 to one of: {:?}",
                cfg.profiles.iter().map(|p| p.name.clone()).collect::<Vec<_>>()
            )
        })
        .clone();
    assert!(!prof.base_url.is_empty(), "the live provider needs a base_url");
    assert!(!prof.model.is_empty(), "the live provider needs a model id");

    let id = prof.name.clone();
    let providers = Arc::new(ProviderRegistry::new());
    providers.register_boxed(
        build_provider(&prof, id.clone(), 600, 3, None, true, &prof.thinking_wire)
            .unwrap_or_else(|e| panic!("could not build the real provider '{id}': {e}")),
    );

    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    register_builtins(&tools.read());

    let dir = std::env::temp_dir().join(format!("close_r10_live_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp workspace");

    // Compactions are counted from the loop event channel — the same JSON the
    // frontend collapses into one "compacted" row.
    let compactions = Arc::new(AtomicUsize::new(0));
    let max_used = Arc::new(AtomicUsize::new(0));
    let seen = compactions.clone();
    let used_seen = max_used.clone();

    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            // A deliberately small window: the point is to CROSS a compaction
            // inside one turn, not to see whether 55 tiny calls fit in 128k.
            context_window: 12_000,
            max_steps: 130,
            max_idle_rounds: 6,
            provider_id: id,
            cwd: dir.to_string_lossy().to_string(),
            intercept: close_core::intercept::InterceptMode::Off,
            ..Default::default()
        },
    )
    .with_event_sink(move |event: &str| {
        if event.contains("context_compacted") {
            seen.fetch_add(1, Ordering::SeqCst);
        }
        // "used" is what the loop measured before it decided: the number this
        // test needs in order to say WHY a compaction did or did not fire.
        if let Some(i) = event.find("\"used\":") {
            let rest = &event[i + 7..];
            let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            if let Ok(v) = rest[..end].parse::<usize>() {
                used_seen.fetch_max(v, Ordering::SeqCst);
            }
        }
    });

    // Phase 1 builds a long run of small steps (the transcript grows slowly);
    // phase 2 pushes ONE oversized tool result over the window, so the loop has
    // to compact in the middle of the turn. What the test then reads is whether
    // the answer still knows the progress and the place.
    let task = format!(
        "\u{5728}\u{5f53}\u{524d}\u{76ee}\u{5f55}\u{91cc}\u{6309}\u{987a}\u{5e8f}\u{505a}\u{4e24}\u{4ef6}\u{4e8b}\u{3002}\n\
         \u{7b2c}\u{4e00}\u{9636}\u{6bb5}\u{ff1a}\u{9010}\u{4e2a}\u{521b}\u{5efa} {FILES} \u{4e2a}\u{6587}\u{4ef6}\u{ff0c}f01.txt \u{5230} f{FILES:02}.txt\u{3002}\n\
         \u{89c4}\u{5219}\u{ff1a}\u{4e00}\u{6b21}\u{5de5}\u{5177}\u{8c03}\u{7528}\u{53ea}\u{521b}\u{5efa}\u{4e00}\u{4e2a}\u{6587}\u{4ef6}\u{ff08}write_file\u{ff09}\u{ff0c}\u{6bcf}\u{5199}\u{5b8c}\u{4e00}\u{4e2a}\u{5c31}\u{7528} run_shell \u{8dd1}\u{4e00}\u{6b21} \"ls -l\" \
         \u{770b}\u{4e00}\u{773c}\u{76ee}\u{5f55}\u{ff08}\u{8fd9}\u{662f}\u{68c0}\u{67e5}\u{ff0c}\u{4e0d}\u{662f}\u{5fc5}\u{987b}\u{6210}\u{529f}\u{ff09}\u{ff1b}\u{4e0d}\u{8981}\u{4e00}\u{6b21}\u{5199}\u{591a}\u{4e2a}\u{6587}\u{4ef6}\u{ff0c}\u{4e5f}\u{4e0d}\u{8981}\u{5199} shell \u{5faa}\u{73af}\u{ff1b}\
         \u{6bcf}\u{4e2a}\u{6587}\u{4ef6}\u{7684}\u{5185}\u{5bb9}\u{5c31}\u{662f}\u{5b83}\u{81ea}\u{5df1}\u{7684}\u{6587}\u{4ef6}\u{540d}\u{3002}\n\
         \u{7b2c}\u{4e8c}\u{9636}\u{6bb5}\u{ff1a}\u{7528} run_shell \u{6267}\u{884c} \"seq 1 12000 > big.txt\"\u{ff0c}\u{7136}\u{540e}\u{7528} read_file \u{6253}\u{5f00} big.txt\u{ff0c}\
         \u{6570}\u{51fa}\u{5b83}\u{6709}\u{591a}\u{5c11}\u{884c}\u{3002}\n\
         \u{6700}\u{540e}\u{7528}\u{4e09}\u{53e5}\u{8bdd}\u{56de}\u{7b54}\u{ff1a}(1) \u{4e00}\u{5171}\u{521b}\u{5efa}\u{4e86}\u{51e0}\u{4e2a}\u{6587}\u{4ef6}\u{ff1b}(2) \u{5b83}\u{4eec}\u{653e}\u{5728}\u{54ea}\u{4e2a}\u{76ee}\u{5f55}\u{ff1b}(3) big.txt \u{6709}\u{591a}\u{5c11}\u{884c}\u{3002}"
    );

    let started = std::time::Instant::now();
    let outcome = agent.run(&task).expect("the live turn must run");
    let elapsed = started.elapsed();

    let on_disk = std::fs::read_dir(&dir)
        .map(|it| {
            it.filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().starts_with('f'))
                .count()
        })
        .unwrap_or(0);
    let marks = compactions.load(Ordering::SeqCst);

    println!(
        "[R10-C2] max_used_tokens={} (window 12000)", 
        max_used.load(Ordering::SeqCst)
    );
    println!(
        "[R10-C2] provider={} model={} steps={} model_calls={} tool_calls={} compactions={} \
         prompt_tokens={} completion_tokens={} files_on_disk={} duration_ms={}",
        prof.name,
        prof.model,
        outcome.steps,
        outcome.model_calls,
        outcome.tool_calls,
        marks,
        outcome.total_prompt_tokens,
        outcome.total_completion_tokens,
        on_disk,
        elapsed.as_millis()
    );
    println!("[R10-C2] answer: {}", outcome.answer);

    assert!(
        outcome.steps >= 50,
        "the round requires 50+ steps; this run took {} (tool_calls={}, files={})",
        outcome.steps,
        outcome.tool_calls,
        on_disk
    );
    assert!(
        marks >= 1,
        "no compaction fired, so the run did not test what it was opened for \
         (steps={}, prompt_tokens={})",
        outcome.steps,
        outcome.total_prompt_tokens
    );
    assert_eq!(on_disk, FILES, "the files the model says it wrote must exist");
    assert!(
        outcome.answer.contains(&FILES.to_string()),
        "after compaction the model must still state its PROGRESS; answer: {}",
        outcome.answer
    );
    assert!(
        outcome.answer.contains("big.txt") || outcome.answer.contains(&dir.to_string_lossy().to_string()),
        "and it must still know WHERE it was working; answer: {}",
        outcome.answer
    );
    assert!(!outcome.answer.contains("\u{0}"), "sanity: the answer is text");
}
