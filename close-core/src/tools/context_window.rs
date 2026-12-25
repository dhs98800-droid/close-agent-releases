//! context_window - the model asks how much room is left, and opens a new one.
//!
//! The kernel has always COMPUTED both numbers: `context_budget` classifies
//! the pressure, and the agent compacts when it crosses a threshold. But the
//! model could not see either. A model that cannot measure its own budget
//! cannot decide to compact BEFORE it happens - it discovers the ceiling by
//! being cut off, which loses the turn.
//!
//! Two tools, both read-only:
//!
//! * `context_budget` - how full the window is right now, and what happens
//!   at each threshold;
//! * `new_context_window` - start the NEXT turn in a fresh window, keeping
//!   a written handoff so the work does not lose its thread.
//!
//! The live numbers are published by the agent on the tool-call thread (the
//! same thread-local pattern `ask_user` uses), so a tool call sees the
//! budget of THIS run and not a global guess.

use std::cell::RefCell;
use std::sync::Arc;

use crate::context_budget::{pressure, remaining, Budget, Pressure};
use crate::tool::{object_schema, Tool, ToolArgs, ToolOutput, ToolSpec};

/// What the agent knows about the window it is running in.
#[derive(Debug, Clone, Copy)]
pub struct WindowState {
    /// Tokens already in the request that was about to be sent.
    pub used: usize,
    /// The model's window in tokens.
    pub window: usize,
    /// Steps taken so far in this turn.
    pub steps: usize,
    /// The step ceiling for this turn (0 = unlimited).
    pub max_steps: usize,
}

/// Opens a fresh window for the next turn.
///
/// Returns the handoff text the model wrote, so the next window starts with
/// the reason the old one was closed rather than with nothing.
pub type NewWindow = Arc<dyn Fn(String) -> anyhow::Result<String> + Send + Sync>;

/// v3.0.6 M1 — a STRUCTURED checkpoint the MODEL writes at a subtask boundary.
///
/// This is the shape AgentFold (arXiv:2510.24699 §3.3) calls a folding
/// directive: `{"range": [k, t-1], "summary": σ}`, where the summary text σ is
/// chosen by the agent itself rather than by a rule. HiAgent
/// (arXiv:2408.09559, abstract + §3.2) does the same at a SUBGOAL boundary:
/// when a subgoal is complete, its action-observation pairs are replaced by one
/// summarised observation.
///
/// The four fields are the four things a resumed subtask needs: what was done,
/// what it concluded, what is next, and the facts that must not be lost.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelCheckpoint {
    pub done: String,
    pub conclusion: String,
    pub next: String,
    /// Facts the model says must survive the fold, verbatim.
    pub must_keep: Vec<String>,
}

/// Receives the model's checkpoint and arms one fold.
pub type CheckpointSink = Arc<dyn Fn(ModelCheckpoint) + Send + Sync>;

thread_local! {
    static WINDOW: RefCell<Option<WindowState>> = const { RefCell::new(None) };
    static NEW_WINDOW: RefCell<Option<NewWindow>> = const { RefCell::new(None) };
    static CHECKPOINT: RefCell<Option<CheckpointSink>> = const { RefCell::new(None) };
}

/// Capture this thread's three bridges so `util::off_runtime` can re-install
/// them on the thread that runs a tool body.
///
/// v3.0.6: without this, EVERY tool that reads these slots saw None in the GUI
/// (a Tokio runtime) and only the tests — which have no runtime and therefore
/// never take the extra thread — saw the published values.
fn snapshot_bridges() -> Option<crate::util::ThreadSnapshot> {
    let window = WINDOW.with(|slot| *slot.borrow());
    let opener = NEW_WINDOW.with(|slot| slot.borrow().clone());
    let sink = CHECKPOINT.with(|slot| slot.borrow().clone());
    if window.is_none() && opener.is_none() && sink.is_none() {
        return None;
    }
    Some(Box::new(move || {
        if let Some(w) = window {
            WINDOW.with(|slot| *slot.borrow_mut() = Some(w));
        }
        if let Some(o) = opener {
            NEW_WINDOW.with(|slot| *slot.borrow_mut() = Some(o));
        }
        if let Some(k) = sink {
            CHECKPOINT.with(|slot| *slot.borrow_mut() = Some(k));
        }
    }))
}

/// Register the snapshot with `util::off_runtime` once per process.
fn ensure_bridge_registered() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| crate::util::register_thread_bridge(snapshot_bridges));
}

/// Install the checkpoint sink for the duration of `f`.
pub fn with_checkpoint_sink<R>(sink: CheckpointSink, f: impl FnOnce() -> R) -> R {
    ensure_bridge_registered();
    struct Restore(Option<CheckpointSink>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let old = self.0.take();
            CHECKPOINT.with(|slot| *slot.borrow_mut() = old);
        }
    }
    let old = CHECKPOINT.with(|slot| slot.replace(Some(sink)));
    let _guard = Restore(old);
    f()
}

/// Publish the live window state for the duration of `f`.
pub fn with_window_state<R>(state: WindowState, f: impl FnOnce() -> R) -> R {
    ensure_bridge_registered();
    struct Restore(Option<WindowState>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let old = self.0.take();
            WINDOW.with(|slot| *slot.borrow_mut() = old);
        }
    }
    let old = WINDOW.with(|slot| slot.replace(Some(state)));
    let _guard = Restore(old);
    f()
}

/// Install the "open a new window" action for the duration of `f`.
pub fn with_new_window<R>(opener: NewWindow, f: impl FnOnce() -> R) -> R {
    ensure_bridge_registered();
    struct Restore(Option<NewWindow>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let old = self.0.take();
            NEW_WINDOW.with(|slot| *slot.borrow_mut() = old);
        }
    }
    let old = NEW_WINDOW.with(|slot| slot.replace(Some(opener)));
    let _guard = Restore(old);
    f()
}

fn current() -> Option<WindowState> {
    WINDOW.with(|slot| *slot.borrow())
}

/// The pressure as the model should read it.
fn pressure_label(p: Pressure) -> &'static str {
    match p {
        Pressure::Calm => "calm - room to keep going",
        Pressure::Warn => "warn - the window is filling; summarise before you need the room",
        Pressure::Compact => "compact - the transcript will be summarised at the next step",
        Pressure::Reset => "reset - the window is full; open a new one to continue",
    }
}

pub struct ContextBudgetTool;

impl Tool for ContextBudgetTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "context_budget".into(),
            description: "Show how full this conversation's context window is right now. Use it before a long run of reads or edits to decide whether to summarise or open a new window. Returns used tokens, the window, tokens left, the pressure level and what happens at each threshold.".into(),
            parameters: object_schema(Vec::<&str>::new(), serde_json::json!({})),
        }
    }

    fn run(&self, _args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let Some(state) = current() else {
            return Ok("context_budget: this run reports no window (the caller did not publish one). The budget is UNKNOWN - do not read this as 'no limit'.".to_string());
        };
        let budget = Budget::new(state.window);
        let left = remaining(state.used, &budget);
        let p = pressure(state.used, &budget);
        let pct = if state.window == 0 {
            0
        } else {
            (state.used * 100 / state.window).min(100)
        };
        let steps = if state.max_steps == 0 {
            format!("{} (unlimited)", state.steps)
        } else {
            format!("{} of {}", state.steps, state.max_steps)
        };
        Ok(format!(
            "context window: {used} of {window} tokens used ({pct}%), {left} left\npressure: {pressure}\nsteps: {steps}\n\nThresholds: at 70% the tool output is trimmed; at 85% the transcript is summarised at the next step; at 95% (not 100%) it is replaced by a fresh window. Call new_context_window with a handoff note to start that fresh window now.",
            used = state.used,
            window = state.window,
            pct = pct,
            left = left,
            pressure = pressure_label(p),
            steps = steps,
        ))
    }
}

pub struct NewContextWindowTool;

impl Tool for NewContextWindowTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "new_context_window".into(),
            description: "Start the NEXT turn in a fresh context window. Use it when context_budget reports the window is nearly full, or when the task has moved to a phase that no longer needs the early transcript. You MUST write a handoff note first: the next window starts with that note instead of the old transcript, so anything you leave out is lost.".into(),
            parameters: object_schema(
                vec!["handoff"],
                serde_json::json!({
                    "handoff": {
                        "type": "string",
                        "description": "What the next window must know: the goal, what is done, which files matter, and what is still open."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let handoff = args
            .get("handoff")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if handoff.is_empty() {
            return Ok("new_context_window: refusing to open a window with no handoff. The next window would start blank and the goal would be lost. Write the handoff and call again.".to_string());
        }
        let opener = NEW_WINDOW.with(|slot| slot.borrow().clone());
        let Some(opener) = opener else {
            return Ok("new_context_window: this build cannot open a window from inside a turn (no opener is installed). Finish the turn with a handoff summary and let the user start the next one.".to_string());
        };
        let reply = opener(handoff)?;
        Ok(reply)
    }
}

pub struct ContextCheckpointTool;

impl Tool for ContextCheckpointTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "context_checkpoint".into(),
            description: "Fold the transcript yourself at a subtask boundary. Call this when one piece of work is FINISHED (tests pass, a file is written, a question is answered) and the steps that produced it will not be needed again. You write the four things the next step needs — done / conclusion / next / must_keep — and the transcript before this point is replaced by exactly that. Unlike context_budget, which only reports pressure, this ACTS: use it before a long run of reads, not after the window is full.".into(),
            parameters: object_schema(
                vec!["done", "conclusion"],
                serde_json::json!({
                    "done": {
                        "type": "string",
                        "description": "What was accomplished since the last fold, in your own words."
                    },
                    "conclusion": {
                        "type": "string",
                        "description": "The result or decision this subtask reached — the thing a later step must not re-derive."
                    },
                    "next": {
                        "type": "string",
                        "description": "What the next step is going to do."
                    },
                    "must_keep": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Facts that must survive verbatim: a path, an exact error, a value, a constraint."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let done = args.get("done").and_then(|v| v.as_str()).unwrap_or("").trim();
        let conclusion = args
            .get("conclusion")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if done.is_empty() || conclusion.is_empty() {
            return Ok("context_checkpoint: refusing a checkpoint with no `done` and `conclusion`. A fold that carries neither loses the subtask; write both and call again.".to_string());
        }
        let next = args.get("next").and_then(|v| v.as_str()).unwrap_or("").trim();
        let mut must_keep: Vec<String> = Vec::new();
        if let Some(items) = args.get("must_keep").and_then(|v| v.as_array()) {
            for item in items {
                if let Some(s) = item.as_str() {
                    let t = s.trim();
                    if !t.is_empty() {
                        must_keep.push(t.to_string());
                    }
                }
            }
        }
        let checkpoint = ModelCheckpoint {
            done: done.to_string(),
            conclusion: conclusion.to_string(),
            next: next.to_string(),
            must_keep,
        };
        let sink = CHECKPOINT.with(|slot| slot.borrow().clone());
        let Some(sink) = sink else {
            return Ok("context_checkpoint: this run cannot fold from inside a tool call (no sink is installed). Use context_budget to read the pressure, and let the loop fold at its threshold.".to_string());
        };
        let kept = checkpoint.must_keep.len();
        // T-P2-68: the fold has a character ceiling (agent::CHECKPOINT_MAX_CHARS,
        // 2600). A checkpoint past it was CLIPPED by the loop — facts the model
        // marked must_keep were dropped — while this tool still answered
        // "checkpoint recorded ... nothing else is required". The ceiling is
        // checked here, where the model can still do something about it.
        const CHECKPOINT_MAX_CHARS: usize = 2_600;
        // P2-61: measure the text the renderer will actually build (header +
        // section labels + the four sections + the append-only ledger), not
        // just the four field lengths. The old sum let a checkpoint it called
        // "recorded" be clipped by the renderer's own overhead.
        let size = crate::agent::model_checkpoint_assembled_len(
            &checkpoint,
            &crate::agent::DecisionLedger::default(),
            usize::MAX,
        );
        if size > CHECKPOINT_MAX_CHARS {
            return Ok(format!(
                "context_checkpoint: NOT recorded — the rendered checkpoint is {size} characters including its header, section labels and the fold ledger (ceiling {CHECKPOINT_MAX_CHARS}). A longer checkpoint is CLIPPED by the loop, which would silently drop facts you marked must_keep. Shorten `done` / `conclusion` / `next` (keep every must_keep entry) and call again."
            ));
        }
        sink(checkpoint);
        Ok(format!(
            "checkpoint recorded: the transcript before this point will be replaced by your \
             four sections at the next step ({} fact(s) kept verbatim). Continue with the next \
             step; nothing else is required.",
            kept
        ))
    }
}

/// The tool-side view of the window, for tests and for the GUI's own chip.
pub fn window_state() -> Option<WindowState> {
    current()
}

/// v3.0.6 — the bridge that makes the model's own fold work in the GUI.
///
/// The agent publishes the sink on the thread that drives the turn. Every tool
/// body then runs on ANOTHER thread (util::off_runtime, so reqwest::blocking gets
/// a plain thread), and thread-locals do not cross that boundary — so before this
/// the tool answered "no sink is installed" in the product while every in-process
/// test passed (a test has no Tokio runtime, so it never takes the extra thread).
///
/// This test runs INSIDE a Tokio runtime (the GUI's situation), calls the real
/// tool through the same util::off_runtime call tool.rs makes, and proves the
/// hand-off really happened by comparing thread ids.
#[cfg(test)]
mod off_runtime_bridge_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn args() -> ToolArgs {
        serde_json::json!({
            "done": "归档 docs",
            "conclusion": "映射表保留",
            "next": "跑测试",
            "must_keep": ["/repo/src/a.rs 不要改"]
        })
    }

    #[test]
    fn the_checkpoint_sink_reaches_the_tool_body_across_off_runtime() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        type Seen = Vec<(ModelCheckpoint, std::thread::ThreadId)>;
        let seen: Arc<Mutex<Seen>> = Arc::new(Mutex::new(Vec::new()));
        let seen_in = seen.clone();

        let (text, publisher) = rt.block_on(async move {
            let publisher = std::thread::current().id();
            let result = with_checkpoint_sink(
                Arc::new(move |checkpoint| {
                    seen_in
                        .lock()
                        .unwrap()
                        .push((checkpoint, std::thread::current().id()));
                }),
                || {
                    // The exact call tool.rs::execute_with_progress makes.
                    crate::util::off_runtime(|| ContextCheckpointTool.run(args()))
                },
            );
            (result.map(|r| r.to_string()).unwrap_or_default(), publisher)
        });

        assert!(
            text.contains("checkpoint recorded"),
            "the tool body did not see the sink: {text}"
        );
        let recorded = seen.lock().unwrap();
        assert_eq!(recorded.len(), 1, "the fold was never armed");
        let (checkpoint, body_thread) = &recorded[0];
        assert_ne!(
            *body_thread, publisher,
            "the body ran on the publisher thread, so this proves nothing about off_runtime"
        );
        assert_eq!(checkpoint.done, "归档 docs");

        // What the loop turns that into: the folded message must be a real
        // checkpoint with the section protocol, not the four raw fields.
        let ledger = crate::agent::DecisionLedger::parse("");
        let folded = crate::agent::model_checkpoint_text(checkpoint, &ledger, 12);
        for label in ["## Done", "## Must keep", "## Key Decisions"] {
            assert!(folded.contains(label), "the folded message lost {label}:\n{folded}");
        }
    }

    /// The same property through the entry point the PRODUCT uses:
    /// `ToolRegistry::execute_with_progress`, which is the one place that calls
    /// `util::off_runtime` for every tool body (tool.rs). The test above calls
    /// off_runtime directly, so it would keep passing if the registry ever
    /// stopped routing through it — this one would not.
    #[test]
    fn the_registry_entry_point_carries_the_sink_too() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        type Seen = Vec<(ModelCheckpoint, std::thread::ThreadId)>;
        let seen: Arc<Mutex<Seen>> = Arc::new(Mutex::new(Vec::new()));
        let seen_in = seen.clone();

        let (output, publisher) = rt.block_on(async move {
            let publisher = std::thread::current().id();
            let registry = crate::tool::ToolRegistry::new();
            registry.register(ContextCheckpointTool);
            let progress: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_| {});
            let result = with_checkpoint_sink(
                Arc::new(move |checkpoint| {
                    seen_in
                        .lock()
                        .unwrap()
                        .push((checkpoint, std::thread::current().id()));
                }),
                || {
                    registry.execute_with_progress(
                        "context_checkpoint",
                        args(),
                        "call-test-1",
                        &progress,
                    )
                },
            );
            (
                result.map(|r| r.output).unwrap_or_default(),
                publisher,
            )
        });

        assert!(
            output.contains("checkpoint recorded"),
            "the registry path did not reach the sink: {output}"
        );
        let recorded = seen.lock().unwrap();
        assert_eq!(recorded.len(), 1, "the fold was never armed");
        assert_ne!(
            recorded[0].1, publisher,
            "the registry ran the body on the publisher thread, not through off_runtime"
        );
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// P2-60: every thread-local bridge must be restored by a Drop guard even
    /// when the body panics (a panic caught by catch_unwind is a normal path).
    #[test]
    fn p2_60_bridges_are_restored_after_a_panic() {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_window_state(
                WindowState { used: 1, window: 10, steps: 1, max_steps: 0 },
                || panic!("boom"),
            );
        }));
        assert!(r.is_err());
        assert!(window_state().is_none(), "window bridge leaked after panic");

        let opener: NewWindow = Arc::new(|_| Ok("opened".to_string()));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_new_window(opener, || panic!("boom"));
        }));
        assert!(r.is_err());
        let out = NewContextWindowTool
            .run(serde_json::json!({"handoff": "next"}))
            .unwrap()
            .to_string();
        assert!(out.contains("no opener is installed"), "new-window bridge leaked: {out}");

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in = calls.clone();
        let sink: CheckpointSink = Arc::new(move |_| {
            calls_in.fetch_add(1, Ordering::SeqCst);
        });
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_checkpoint_sink(sink, || panic!("boom"));
        }));
        assert!(r.is_err());
        let out = ContextCheckpointTool
            .run(serde_json::json!({"done": "a", "conclusion": "b"}))
            .unwrap()
            .to_string();
        assert!(out.contains("no sink is installed"), "checkpoint bridge leaked: {out}");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    /// P2-61: the tool's ceiling check summed only the four fields, so a
    /// checkpoint whose rendered text (header + labels) exceeded the fold slot
    /// was reported "recorded" and then clipped by the renderer.
    #[test]
    fn p2_61_checkpoint_ceiling_includes_header_labels_and_ledger() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in = calls.clone();
        let sink: CheckpointSink = Arc::new(move |_| {
            calls_in.fetch_add(1, Ordering::SeqCst);
        });
        let done = "a".repeat(2500);
        let out = with_checkpoint_sink(sink, || {
            ContextCheckpointTool
                .run(serde_json::json!({
                    "done": done,
                    "conclusion": "c",
                    "next": "d",
                    "must_keep": ["k"]
                }))
                .unwrap()
                .to_string()
        });
        assert!(out.contains("NOT recorded"), "{out}");
        assert_eq!(calls.load(Ordering::SeqCst), 0, "a clipped checkpoint must not reach the fold");
    }
}
