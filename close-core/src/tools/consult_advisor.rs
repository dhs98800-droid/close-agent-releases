//! consult_advisor — let the worker ask the second model for a review.
//!
//! The tool is thin on purpose: the advisor itself lives in crate::advisor, and
//! this only carries the model's question to the advisor installed for THIS run
//! (thread-local). With no advisor configured the call is a successful tool
//! result that says so — an error would make the model retry a capability the
//! user never configured.

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct ConsultAdvisorTool;

impl Tool for ConsultAdvisorTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "consult_advisor".into(),
            description: "Ask an independent reviewer model (ADVISOR) for a second opinion on a plan. Use when two designs compete or a failure persists. Not a completion check or permission grant; its notes are advice, not user approval. Returns review notes as text; runs no tools."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["question"],
                serde_json::json!({
                    "question": {
                        "type": "string",
                        "description": "The decision you want reviewed, in one or two sentences."
                    },
                    "context": {
                        "type": "string",
                        "description": "Failing output, options, or diff summary for review."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let question = args.get("question").and_then(|v| v.as_str()).unwrap_or("").trim();
        if question.is_empty() {
            return Err(anyhow::anyhow!("consult_advisor: 'question' must be non-empty"));
        }
        let context = args.get("context").and_then(|v| v.as_str()).unwrap_or("");
        match crate::advisor::consult_active(question, context) {
            Some(a) => Ok(format!(
                "advisor: {model} · {trigger} · {verdict} · {ms}ms\n---\n{body}\n---",
                model = a.model,
                trigger = a.trigger.as_str(),
                verdict = a.verdict.as_str(),
                ms = a.latency_ms,
                body = a.text.trim()
            )),
            None if crate::advisor::has_active() => Ok(
                "advisor: the advisor model did not answer (provider error or empty reply). \
                 Continue with your own judgement; this is not a task failure."
                    .to_string(),
            ),
            None => Ok(
                "advisor: no advisor is configured for this run. Ask the user to pick an advisor \
                 model in Settings, or continue without one."
                    .to_string(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_is_stable_and_requires_a_question() {
        let t = ConsultAdvisorTool;
        let s = t.spec();
        assert_eq!(s.name, "consult_advisor");
        assert!(s.description.contains("ADVISOR"));
        assert_eq!(s.parameters["required"][0], "question");
        assert!(t.run(serde_json::json!({})).is_err());
        assert!(t.run(serde_json::json!({"question": "  "})).is_err());
    }

    #[test]
    fn without_an_active_advisor_the_call_is_a_helpful_success() {
        let out = ConsultAdvisorTool
            .run(serde_json::json!({"question": "is this done?"}))
            .unwrap();
        assert!(out.contains("no advisor is configured"));
    }
}
