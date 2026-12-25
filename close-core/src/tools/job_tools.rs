//! job_list / job_output / job_kill — the generic background-job controller,
//! mirroring reference packages/jobs/tool-jobs. Backed by close-core::jobs (terminal
//! background sends and any host-registered job). The owner filter comes from
//! the tool execution context.

use crate::jobs;
use crate::tool::{object_schema, str_param, Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct JobListTool;

impl Tool for JobListTool {
    fn read_only(&self) -> bool {
        true
    }
    fn concurrency_safe(&self, _args: &serde_json::Value) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "job_list".into(),
            description: "List your background jobs with ids, kinds and statuses. Includes running and finished jobs.".into(),
            parameters: object_schema(Vec::<&str>::new(), serde_json::json!({})),
        }
    }
    fn run(&self, _args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let owner = crate::tool_ctx::current_owner();
        let list = jobs::job_list(Some(&owner));
        if list.is_empty() {
            return Ok("(no background jobs)".to_string());
        }
        let lines: Vec<String> = list
            .iter()
            .map(|j| {
                let detail = j.detail();
                let suffix = if detail.is_empty() {
                    String::new()
                } else {
                    format!(" detail={detail}")
                };
                format!(
                    "{} [{}] {} label={}{}",
                    j.id,
                    j.kind,
                    j.status().as_str(),
                    j.label,
                    suffix
                )
            })
            .collect();
        Ok(lines.join("\n"))
    }
}

pub struct JobOutputTool;

impl Tool for JobOutputTool {
    fn read_only(&self) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "job_output".into(),
            description: "Read a background job's output. Starts at the last offset; optionally wait for the job to finish.".into(),
            parameters: object_schema(
                vec!["job_id"],
                serde_json::json!({
                    "job_id": str_param("Job id returned by the tool that started the background work."),
                    "wait": { "type": "boolean", "description": "Block until the job finishes or the timeout expires; defaults to false." },
                    "timeout_ms": { "type": "number", "description": "Max wait in milliseconds with wait: true (default 30000, capped at 30000)." },
                    "offset": { "type": "integer", "description": "Optional byte offset to start reading at; use the previous next_offset to continue." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let job_id = args
            .get("job_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("job_output: missing required parameter 'job_id'"))?
            .to_string();
        let wait = args.get("wait").and_then(|v| v.as_bool()).unwrap_or(false);
        let timeout_ms = args.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(30_000);
        let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let out = jobs::job_output(&job_id, offset, 16 * 1024, wait, timeout_ms)
            .map_err(|e| anyhow::anyhow!("job_output: {e}"))?;
        let mut text = format!(
            "job {} kind={} status={} running={}\nnext_offset={} total_bytes={}",
            out.job_id,
            out.kind,
            out.status,
            out.running,
            out.next_offset,
            out.total_bytes
        );
        if !out.detail.is_empty() {
            text.push_str(&format!("\ndetail: {}", out.detail));
        }
        text.push('\n');
        if out.output.is_empty() {
            text.push_str("(no new output)");
        } else {
            text.push_str(&out.output);
        }
        Ok(text)
    }
}

pub struct JobKillTool;

impl Tool for JobKillTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "job_kill".into(),
            description: "Stop a running background job and request its cancellation.".into(),
            parameters: object_schema(
                vec!["job_id"],
                serde_json::json!({
                    "job_id": str_param("Job id returned by the tool that started the background work."),
                    "reason": str_param("Optional short reason, recorded in the log and forwarded to the job.")
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let job_id = args
            .get("job_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("job_kill: missing required parameter 'job_id'"))?;
        let reason = args.get("reason").and_then(|v| v.as_str());
        let job = jobs::job_kill(job_id, reason)
            .map_err(|e| anyhow::anyhow!("job_kill: {e}"))?;
        Ok(format!(
            "requested cancellation of job {}; status={}",
            job.id,
            job.status().as_str()
        ))
    }
}
