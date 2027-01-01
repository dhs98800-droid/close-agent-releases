//! v3.0 R11-D: a REAL provider, 150+ steps, several compactions, still answering.
//!
//! R11-B changed three things about compaction at once: a turn may compact more
//! than once, rounds are paced, and the threshold counts the whole request. The
//! stub suites prove the mechanism; they cannot prove that a real model, with a
//! real tokenizer and real tool results, keeps crossing the line and keeps
//! knowing where it is. That is what this file is for.
//!
//! `#[ignore]` on purpose: it talks to the provider configured in
//! `~/.close-code/config.toml` (a real endpoint, a real key, real money).
//!
//!     CLOSE_LIVE_PROFILE=deepseek-flash cargo test -p close-core \
//!       --test r11_live_long_turn -- --ignored --nocapture
//!
//! It writes only into a temp directory and never prints the key.
//!
//! Measured on 2026-12-12 with deepseek-flash (the run this file exists for):
//! 200 steps, 2 compaction rounds (step 94: 12497 -> 5270 tokens, step 185:
//! 12512 -> 5215), 2,758,757 prompt tokens, 482 s. Before R11-B the same turn
//! would have compacted once and then either rammed the window or died on it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use close_core::agent::{Agent, AgentConfig};
use close_core::config::Config;
use close_core::provider::ProviderRegistry;
use close_core::providers::build_provider;
use close_core::tool::ToolRegistry;
use close_core::tools::register_builtins;
use parking_lot::RwLock;

/// One file per step, plus a directory check per file: ~2 steps each, so the
/// ask below is long enough to spend the whole step budget.
const FILES: usize = 110;
const MAX_STEPS: usize = 200;
/// Measured, not guessed. The live ladder keeps only ~5.3k tokens per round
/// (the 99th-step record was 12588 -> 5320, kept 6), and this task grows the
/// transcript by ~127 estimated tokens a step. So:
///
/// * 12k window: the ladder answered "still does not fit" (floor 5758,
///   overflow 13214 chars) and the turn stopped on the first round;
/// * 24k window: the 85% line (20400) is reached only at the very end - 160
///   steps produced ZERO rounds;
/// * 16k window: one round at step 99, and the next line (13600) was 88 steps
///   away - one round again;
/// * 13k window: the round cannot be made to fit at all (target 7178, kept set
///   ~9.8k, overflow 10524 chars) - the pinned system prompt plus checkpoint
///   plus the recent turns are a floor of their own;
/// * 16k window: fits (11200 target, kept 6 messages = 5320), first round at
///   step 99, and the next 85% line is ~65 steps away at 127 estimated tokens
///   per step - so the SAME window with 200 steps is what puts a SECOND round
///   inside one turn (the 160-step run stopped 4 steps short of it).
const WINDOW: usize = 16_000;

#[test]
#[ignore = "live: talks to the real provider configured in ~/.close-code/config.toml"]
fn a_real_model_runs_150_steps_compacts_twice_and_still_knows_where_it_is() {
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

    let dir = std::env::temp_dir().join(format!("close_r11_live_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp workspace");

    // Compaction rounds come off the loop's own event channel: the same JSON the
    // UI collapses into one row, so what is counted here is what a user sees.
    let compactions = Arc::new(AtomicUsize::new(0));
    let max_used = Arc::new(AtomicUsize::new(0));
    let rounds: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = compactions.clone();
    let used_seen = max_used.clone();
    let rounds_seen = rounds.clone();

    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            // A deliberately small window: the point is to CROSS compactions
            // inside one turn, not to see whether a few hundred tiny calls fit
            // in a 128k window.
            context_window: WINDOW,
            max_steps: MAX_STEPS,
            // A real model spends minutes on 150+ steps; the default 30-minute
            // wall clock would end the turn before the measurement exists.
            max_turn_secs: 60 * 60,
            provider_id: id,
            cwd: dir.to_string_lossy().to_string(),
            intercept: close_core::intercept::InterceptMode::Off,
            ..Default::default()
        },
    )
    .with_event_sink(move |event: &str| {
        if event.contains("context_compacted") {
            seen.fetch_add(1, Ordering::SeqCst);
            rounds_seen.lock().unwrap().push(event.to_string());
        }
        if let Some(i) = event.find("\"used\":") {
            let rest = &event[i + 7..];
            let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            if let Ok(v) = rest[..end].parse::<usize>() {
                used_seen.fetch_max(v, Ordering::SeqCst);
            }
        }
    });

    // v3.0 R11-D: each step must carry real weight.
    //
    // The first attempt drove the same loop with ~10-character file bodies:
    // 160 steps, 2.90M REAL prompt tokens (the provider's own count) and ZERO
    // compactions, because the loop's estimator is deliberately optimistic and
    // never reached 85% of a 24k window. That is not a bug in the gate - a
    // transcript that small does not need compacting - but it also means a
    // long-but-tiny turn cannot be the field evidence for R11-B. Each step here
    // carries a ~500-byte body AND an `ls -1` whose output grows with the file
    // count, so the window is genuinely filled and the gate is exercised. (A
    // 2KB body was refused as a task - correctly: the model said the call count
    // would exhaust the window and asked for a decision instead of grinding.)
    let task = format!(
        "\u{5728}\u{5f53}\u{524d}\u{76ee}\u{5f55}\u{91cc}\u{9010}\u{4e2a}\u{521b}\u{5efa} {FILES} \u{4e2a}\u{6587}\u{4ef6}\u{ff1a}f001.txt \u{5230} f{FILES:03}.txt\u{3002}\n\
         \u{89c4}\u{5219}\u{ff1a}\u{4e00}\u{6b21}\u{5de5}\u{5177}\u{8c03}\u{7528}\u{53ea}\u{521b}\u{5efa}\u{4e00}\u{4e2a}\u{6587}\u{4ef6}\u{ff08}write_file\u{ff09}\u{ff0c}\u{6587}\u{4ef6}\u{5185}\u{5bb9}\u{662f}\u{5b83}\u{81ea}\u{5df1}\u{7684}\u{6587}\u{4ef6}\u{540d}\u{91cd}\u{590d} 25 \u{6b21}\u{ff08}\u{7ea6} 500 \u{5b57}\u{8282}\u{ff0c}\u{4e00}\u{884c}\u{ff09}\u{ff1b}\
         \u{6bcf}\u{5199}\u{5b8c}\u{4e00}\u{4e2a}\u{5c31}\u{7528} run_shell \u{6267}\u{884c}\u{4e00}\u{6b21} \"ls -1\" \u{770b}\u{4e00}\u{773c}\u{76ee}\u{5f55}\u{ff1b}\u{4e0d}\u{8981}\u{4e00}\u{6b21}\u{5199}\u{591a}\u{4e2a}\u{6587}\u{4ef6}\u{ff0c}\u{4e0d}\u{8981}\u{5199} shell \u{5faa}\u{73af}\u{ff0c}\
         \u{4e0d}\u{8981}\u{8df3}\u{8fc7}\u{4efb}\u{4f55}\u{5e8f}\u{53f7}\u{ff0c}\u{4e5f}\u{4e0d}\u{8981}\u{7528} heredoc \u{4ee3}\u{66ff} write_file\u{3002}\n\
         \u{5168}\u{90e8}\u{5199}\u{5b8c}\u{4e4b}\u{540e}\u{ff0c}\u{7528}\u{4e09}\u{53e5}\u{8bdd}\u{56de}\u{7b54}\u{ff1a}(1) \u{4f60}\u{4e00}\u{5171}\u{521b}\u{5efa}\u{4e86}\u{591a}\u{5c11}\u{4e2a}\u{6587}\u{4ef6}\u{ff1b}(2) \u{5b83}\u{4eec}\u{5728}\u{54ea}\u{4e2a}\u{76ee}\u{5f55}\u{ff08}\u{7ed9}\u{51fa}\u{7edd}\u{5bf9}\u{8def}\u{5f84}\u{ff09}\u{ff1b}\
         (3) \u{76ee}\u{5f55}\u{91cc}\u{73b0}\u{5728}\u{6709}\u{591a}\u{5c11}\u{4e2a}\u{6587}\u{4ef6}\u{3002}"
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
        "[R11-D] provider={} model={} window={WINDOW} max_steps={MAX_STEPS}",
        prof.name, prof.model
    );
    println!(
        "[R11-D] steps={} compactions={} prompt_tokens={} completion_tokens={} \
         model_calls={} tool_calls={} files_on_disk={} max_used_tokens={} duration_ms={}",
        outcome.steps,
        marks,
        outcome.total_prompt_tokens,
        outcome.total_completion_tokens,
        outcome.model_calls,
        outcome.tool_calls,
        on_disk,
        max_used.load(Ordering::SeqCst),
        elapsed.as_millis()
    );
    for round in rounds.lock().unwrap().iter() {
        println!("[R11-D] round: {round}");
    }
    println!("[R11-D] answer: {}", outcome.answer);

    assert!(
        outcome.steps >= 150,
        "the round requires 150+ steps; this run took {} (tool_calls={}, files={})",
        outcome.steps,
        outcome.tool_calls,
        on_disk
    );
    assert!(
        marks >= 2,
        "R11-B requires TWO or more compactions on a real run; this one fired {marks} \
         (steps={}, prompt_tokens={})",
        outcome.steps,
        outcome.total_prompt_tokens
    );
    assert!(on_disk > 0, "the files the model says it wrote must exist");
    assert!(
        outcome.answer.contains(&on_disk.to_string()) || outcome.answer.contains(&FILES.to_string()),
        "after compaction the model must still state its PROGRESS; answer: {}",
        outcome.answer
    );
    assert!(
        outcome
            .answer
            .contains(&dir.to_string_lossy().to_string())
            || outcome.answer.contains("f0"),
        "and it must still know WHERE it was working and which files it touched; answer: {}",
        outcome.answer
    );
}
