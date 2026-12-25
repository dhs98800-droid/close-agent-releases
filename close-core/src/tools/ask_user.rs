//! `ask_user` - ask the user a question and block until they answer.
//!
//! P16: this is the model's only sanctioned channel for high-risk confirmation
//! and ambiguity resolution. The agent installs an ask router (thread-local) on
//! the tool-call thread; `AskUserTool` calls it and blocks until the user
//! answers. Idempotent + no countdown (unlike the retired confirm card).

use std::cell::RefCell;
use std::sync::Arc;

use crate::tool::{object_schema, str_param, Tool, ToolArgs, ToolOutput, ToolSpec};

/// A question the model is asking the user.
#[derive(Debug, Clone)]
pub struct AskRequest {
    pub question: String,
    pub options: Vec<String>,
}

/// Router that delivers the question to the UI and returns the user's answer.
///
/// v1.0.126 (review §13 item 10): the router can FAIL. The GUI used to answer
/// a closed channel with `unwrap_or_default()`, i.e. an empty string, so the
/// model received "the user answered nothing" instead of "this question is
/// gone". `Err` is the only honest answer when nobody can reply.
pub type AskRouter = Arc<dyn Fn(AskRequest) -> anyhow::Result<String> + Send + Sync>;

thread_local! {
    static ASK_ROUTER: RefCell<Option<AskRouter>> = const { RefCell::new(None) };
}

/// Run `f` with the ask router installed on this thread (the tool runs
/// synchronously on the agent's thread).
pub fn with_ask_router<R>(router: AskRouter, f: impl FnOnce() -> R) -> R {
    // P2-60 same-family second place: restore by Drop guard so a panic inside
    // `f` cannot leave a stale ask router installed on this thread.
    struct Restore(Option<AskRouter>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let old = self.0.take();
            ASK_ROUTER.with(|slot| *slot.borrow_mut() = old);
        }
    }
    let old = ASK_ROUTER.with(|slot| slot.replace(Some(router)));
    let _guard = Restore(old);
    f()
}

pub struct AskUserTool;

impl Tool for AskUserTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ask_user".into(),
            description: "Ask the user a question and wait for their answer. Use this when the \
                goal is ambiguous OR before a high-risk operation (see the high-risk table in your \
                instructions). The question must be at most 100 characters — think it through before \
                asking. Ask at most once per task unless a NEW ambiguity arises. \
                Provide 2-5 short options, or leave options empty for free text."
                .into(),
            parameters: object_schema(
                vec!["question"],
                serde_json::json!({
                    "question": str_param("The question to ask the user"),
                    "options": { "type": "array", "items": { "type": "string" }, "description": "2-5 short answer options (optional)" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let question = args
            .get("question")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if question.trim().is_empty() {
            return Err(anyhow::anyhow!("ask_user: missing 'question' argument"));
        }
        // P18 task 3: enforce the ≤100-char limit so the model shortens itself.
        if question.chars().count() > 100 {
            return Err(anyhow::anyhow!(
                "ask_user: question too long ({} chars) — keep it ≤100 chars and re-ask.",
                question.chars().count()
            ));
        }
        let mut options: Vec<String> = Vec::new();
        if let Some(arr) = args.get("options").and_then(|v| v.as_array()) {
            for o in arr.iter().take(5) {
                if let Some(s) = o.as_str() {
                    if !s.trim().is_empty() {
                        options.push(s.to_string());
                    }
                }
            }
        }

        let router = ASK_ROUTER.with(|slot| slot.borrow().clone());
        match router {
            Some(r) => r(AskRequest { question, options }),
            None => Err(anyhow::anyhow!(
                "ask_user: no UI available to answer the question (headless/CLI mode)"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_requires_question() {
        let t = AskUserTool;
        let spec = t.spec();
        assert!(spec.parameters["required"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("question")));
    }

    #[test]
    fn router_receives_question_and_returns_answer() {
        let router: AskRouter = Arc::new(|q| {
            assert!(q.question.contains("disk"));
            Ok("yes".to_string())
        });
        let out = with_ask_router(router, || {
            AskUserTool.run(serde_json::json!({"question": "clean the disk?", "options": ["yes", "no"]}))
        })
        .unwrap();
        assert_eq!(out, "yes");
    }

    #[test]
    fn a_closed_channel_is_an_error_not_an_empty_answer() {
        // v1.0.126 (review §13 item 10): the UI used to turn a dropped sender
        // into `""`, which the model read as "the user said nothing". A closed
        // channel must be a tool error with a readable reason.
        let router: AskRouter = Arc::new(|_q| Err(anyhow::anyhow!("该问题已失效（ask 通道已关闭）")));
        let out = with_ask_router(router, || {
            AskUserTool.run(serde_json::json!({"question": "proceed?"}))
        });
        let err = out.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("已失效"), "expected the explicit expiry error, got {err:?}");
    }

    #[test]
    fn no_router_errors() {
        let out = AskUserTool.run(serde_json::json!({"question": "hi"}));
        assert!(out.is_err());
    }

    #[test]
    fn question_over_100_chars_is_rejected() {
        let long = "\u{95ee}".repeat(101);
        let router: AskRouter = Arc::new(|_q| Ok("yes".to_string()));
        let out = with_ask_router(router, || {
            AskUserTool.run(serde_json::json!({"question": long}))
        });
        let err = out.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("100"), "over-length must be rejected: {err}");
    }

    #[test]
    fn question_under_100_chars_passes() {
        let ok = "\u{95ee}".repeat(100);
        let router: AskRouter = Arc::new(|_q| Ok("yes".to_string()));
        let out = with_ask_router(router, || {
            AskUserTool.run(serde_json::json!({"question": ok}))
        });
        assert!(out.is_ok(), "≤100 chars must pass");
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-60 same-family: the ask router bridge must restore on unwind, or a
    /// later question on this thread is answered by a dead call's router.
    #[test]
    fn p2_60_ask_router_bridge_restores_after_panic() {
        let router: AskRouter = Arc::new(|_| Ok("leaked".to_string()));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_ask_router(router, || panic!("boom"));
        }));
        assert!(r.is_err());
        let out = AskUserTool.run(serde_json::json!({"question": "still there?"}));
        let msg = out.expect_err("ask router leaked after panic").to_string();
        assert!(msg.contains("no UI available"), "{msg}");
    }
}
