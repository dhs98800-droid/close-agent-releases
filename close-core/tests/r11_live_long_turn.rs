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
        "在当前目录里逐个创建 {FILES} 个文件：f001.txt 到 f{FILES:03}.txt。\n\
         规则：一次工具调用只创建一个文件（write_file），文件内容是它自己的文件名重复 25 次（约 500 字节，一行）；\
         每写完一个就用 run_shell 执行一次 \"ls -1\" 看一眼目录；不要一次写多个文件，不要写 shell 循环，\
         不要跳过任何序号，也不要用 heredoc 代替 write_file。\n\
         全部写完之后，用三句话回答：(1) 你一共创建了多少个文件；(2) 它们在哪个目录（给出绝对路径）；\
         (3) 目录里现在有多少个文件。"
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
