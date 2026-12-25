//! v3.0 P2: the model can measure its own context window and open a fresh one.
//!
//! The acceptance is behavioural, and it has three parts:
//!
//! 1. `context_budget` reports the numbers of THIS run, not a global guess;
//! 2. `new_context_window` refuses to open a window with no handoff (an empty
//!    window loses the goal silently), and says so plainly when the host
//!    cannot open one;
//! 3. both are on the model's wire surface, so a model can actually call them.

use close_core::tool::{Tool, ToolArgs};
use close_core::tools::context_window::{
    with_new_window, with_window_state, ContextBudgetTool, NewContextWindowTool,
    WindowState,
};

fn state(used: usize, window: usize) -> WindowState {
    WindowState { used, window, steps: 3, max_steps: 200 }
}

#[test]
fn the_budget_tool_reports_this_runs_numbers() {
    let tool = ContextBudgetTool;
    let out = with_window_state(state(70_000, 100_000), || {
        tool.run(ToolArgs::Object(Default::default())).unwrap()
    });
    assert!(out.contains("70000 of 100000"), "{out}");
    assert!(out.contains("30000 left"), "{out}");
    assert!(out.contains("70%"), "{out}");
    assert!(out.contains("warn"), "70% is the warn threshold: {out}");
}

#[test]
fn without_a_window_the_tool_says_unknown_not_unlimited() {
    let tool = ContextBudgetTool;
    let out = tool.run(ToolArgs::Object(Default::default())).unwrap();
    assert!(out.to_lowercase().contains("unknown"), "{out}");
    assert!(!out.contains("unlimited"), "{out}");
}

#[test]
fn a_window_with_no_handoff_is_refused() {
    let tool = NewContextWindowTool;
    let mut args = serde_json::Map::new();
    args.insert("handoff".to_string(), serde_json::json!("   "));
    let out = with_window_state(state(1, 2), || {
        tool.run(ToolArgs::Object(args)).unwrap()
    });
    assert!(out.contains("refusing"), "{out}");
    assert!(out.contains("handoff"), "{out}");
}

#[test]
fn without_an_opener_the_tool_says_it_cannot_open_one() {
    let tool = NewContextWindowTool;
    let mut args = serde_json::Map::new();
    args.insert("handoff".to_string(), serde_json::json!("the goal"));
    let out = with_window_state(state(1, 2), || {
        tool.run(ToolArgs::Object(args)).unwrap()
    });
    assert!(out.contains("cannot open a window"), "{out}");
}

#[test]
fn a_handoff_opens_exactly_one_window_and_reaches_the_opener() {
    let tool = NewContextWindowTool;
    let mut args = serde_json::Map::new();
    args.insert("handoff".to_string(), serde_json::json!("goal: finish the port; done: the loader; open: the test"));
    let opened = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let out = with_window_state(state(1, 2), || {
        let o = opened.clone();
        let s = seen.clone();
        with_new_window(
            std::sync::Arc::new(move |handoff: String| {
                o.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                *s.lock().unwrap() = handoff.clone();
                Ok(format!("opened window {}", handoff.len()))
            }),
            || tool.run(ToolArgs::Object(args)).unwrap(),
        )
    });
    assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 1);
    let handoff = seen.lock().unwrap().clone();
    assert!(handoff.contains("finish the port"), "{handoff}");
    assert!(out.contains("opened window"), "{out}");
}

#[test]
fn both_tools_are_on_the_models_wire() {
    for name in ["context_budget", "new_context_window"] {
        assert!(
            close_core::tools::MODEL_EXPOSED_TOOLS.contains(&name),
            "{name} is registered but the model cannot see it"
        );
    }
}
