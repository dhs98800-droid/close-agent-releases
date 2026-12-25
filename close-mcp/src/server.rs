//! MCP server over stdio: exposes Close Agent's own tools to an external agent
//! via `close mcp serve --stdio` (JSON-RPC 2.0, MCP 2025-06-18).

use std::io::{BufRead, Write};
use std::sync::Arc;

/// Serialize a response; on failure emit a hand-built error frame instead of
/// panicking. A panic in the request loop drops the transport and takes every
/// in-flight MCP call with it.
fn encode_or_fallback(resp: Response) -> String {
    serde_json::to_string(&resp).unwrap_or_else(|e| {
        format!(
            r#"{{"jsonrpc":"2.0","id":null,"error":{{"code":-32603,"message":"encode failed: {}"}}}}"#,
            e.to_string().replace('"', "'")
        )
    })
}

use serde_json::{json, Value};

use close_core::tool::ToolRegistry;

use crate::jsonrpc::{Request, Response};

/// Handle a single inbound JSON-RPC line. Returns the response line to write,
/// or `None` when the input was a notification (no response expected).
pub fn handle_line(registry: &ToolRegistry, line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let req: Request = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(e) => {
            return Some(encode_or_fallback(Response::err(None, -32700, format!("parse error: {e}"))))
        }
    };
    let id = req.id.clone();
    // Notifications have no id and must not be answered.
    if id.is_none() {
        tracing::debug!(method = %req.method, "mcp: notification");
        return None;
    }
    let result = dispatch(registry, &req);
    let resp = match result {
        Ok(v) => Response::ok(id, v),
        Err((code, msg)) => Response::err(id, code, msg),
    };
    Some(encode_or_fallback(resp))
}

/// A unique task id for one MCP tool call.
///
/// Uniqueness matters under concurrency (invariant I2): two in-flight requests
/// must never share an undo manifest, or one rollback would restore the other's
/// files. The counter makes ids monotonic within a process; the pid separates
/// processes serving the same machine.
fn next_mcp_task_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("mcp-{}-{}-{}", std::process::id(), ts, n)
}

fn dispatch(registry: &ToolRegistry, req: &Request) -> Result<Value, (i64, String)> {
    match req.method.as_str() {
        "initialize" => {
            // v4.0.0 (P2-5): this server exposes tools only. The old
            // CLOSE_MCP_MOCK_RESOURCES branch advertised resources and answered
            // resources/read with hard-coded fake bodies in production builds;
            // it is gone — resources/* are always method-not-found.
            let instructions = std::env::var("CLOSE_MCP_SERVER_INSTRUCTIONS").unwrap_or_default();
            let mut out = json!({
                "protocolVersion": crate::client::PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "close-agent", "version": close_core::CORE_VERSION }
            });
            if !instructions.trim().is_empty() {
                out["instructions"] = Value::String(instructions);
            }
            Ok(out)
        }
        "resources/list" | "resources/templates/list" | "resources/read" => Err((
            -32601,
            "resources are not supported by this server".into(),
        )),
        "ping" => Ok(json!({})),
        "tools/list" => {
            let tools: Vec<Value> = registry
                .specs()
                .into_iter()
                .map(|s| {
                    json!({
                        "name": s.name,
                        "description": s.description,
                        "inputSchema": s.parameters,
                    })
                })
                .collect();
            Ok(json!({ "tools": tools }))
        }
        "tools/call" => {
            let name = req
                .params
                .as_ref()
                .and_then(|p| p.get("name"))
                .and_then(|v| v.as_str())
                .ok_or((-32602, "tools/call requires 'name'".to_string()))?;
            let args = req
                .params
                .as_ref()
                .and_then(|p| p.get("arguments"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            // v1.0.70 (audit B-03): give every MCP tool call its OWN task
            // scope. Without it `journal::current_task()` was empty, so
            // write_file / edit_file / delete_file could not take a pre-image
            // or record an undo entry — the same tool had weaker undo
            // guarantees here than inside the GUI.
            // v4.0.0 (P2-5): a guard Ask rule has no approval channel over
            // stdio, so it must fail closed instead of silently running the
            // tool. Deny is refused by the registry itself.
            if let Some(close_core::tool_pipeline::GuardDecision::Ask { reason }) =
                registry.guard_decision(name, &args)
            {
                let task_id = next_mcp_task_id();
                return Ok(json!({
                    "content": [ { "type": "text", "text": format!(
                        "Error: [guard APPROVAL_UNAVAILABLE] tool \"{name}\" requires approval by the tool guard policy ({reason}), but this MCP server has no approval channel; the call did NOT run."
                    ) } ],
                    "isError": true,
                    "_meta": { "close/task_id": task_id },
                }));
            }
            let task_id = next_mcp_task_id();
            let previous = close_core::journal::current_task();
            close_core::journal::set_current_task(&task_id);
            let outcome = registry.execute(name, args, "mcp-server");
            close_core::journal::set_current_task(&previous);
            match outcome {
                Ok(res) => Ok(json!({
                    "content": [ { "type": "text", "text": res.output } ],
                    "isError": !res.success,
                    "_meta": { "close/task_id": task_id },
                })),
                Err(e) => Ok(json!({
                    "content": [ { "type": "text", "text": format!("Error: {e}") } ],
                    "isError": true,
                    "_meta": { "close/task_id": task_id },
                })),
            }
        }
        other => Err((-32601, format!("method not found: {other}"))),
    }
}

/// Run the blocking stdio server loop until EOF.
pub fn run_stdio(registry: Arc<ToolRegistry>) -> anyhow::Result<()> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        if let Some(resp) = handle_line(&registry, &line) {
            stdout.write_all(resp.as_bytes())?;
            stdout.write_all(b"\n")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use close_core::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};
    use serde_json::json;

    struct Echo;
    impl Tool for Echo {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "echo".into(),
                description: "echo back".into(),
                parameters: json!({ "type": "object", "properties": { "t": { "type": "string" } } }),
            }
        }
        fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
            Ok(args.get("t").and_then(|v| v.as_str()).unwrap_or("").to_string())
        }
    }

    fn reg() -> ToolRegistry {
        let r = ToolRegistry::new();
        r.register(Echo);
        r
    }

    #[test]
    fn initialize_ok() {
        let out = handle_line(&reg(), r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["result"]["protocolVersion"], crate::client::PROTOCOL_VERSION);
    }

    #[test]
    fn tools_list_and_call() {
        let reg = reg();
        let out = handle_line(&reg, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).unwrap();
        assert!(out.contains("\"echo\""));
        let out = handle_line(
            &reg,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"echo","arguments":{"t":"hi"}}}"#,
        )
        .unwrap();
        assert!(out.contains("hi"));
        assert!(out.contains("\"isError\":false"));
    }

    #[test]
    fn notification_has_no_response() {
        assert!(handle_line(&reg(), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
    }

    #[test]
    fn unknown_method_errors() {
        let out = handle_line(&reg(), r#"{"jsonrpc":"2.0","id":9,"method":"nope"}"#).unwrap();
        assert!(out.contains("-32601"));
    }

    // v4.0.0 (P2-5): an ask rule has no approval channel over stdio and must
    // fail closed (the tool body never runs); resources are never advertised.
    #[test]
    fn ask_rule_fails_closed_and_resources_are_not_advertised() {
        let r = reg();
        r.set_guards(close_core::tool_pipeline::ToolGuards::new(
            vec![],
            vec![],
            vec!["echo".into()],
            vec![],
            vec![],
        ));
        let out = handle_line(
            &r,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"echo","arguments":{"t":"hi"}}}"#,
        )
        .unwrap();
        assert!(out.contains("APPROVAL_UNAVAILABLE"), "{out}");
        assert!(out.contains("\"isError\":true"), "{out}");
        assert!(!out.contains("\"text\":\"hi\""), "the body must not run: {out}");

        let init = handle_line(
            &reg(),
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
        )
        .unwrap();
        assert!(!init.contains("\"resources\""), "{init}");
        let res = handle_line(
            &reg(),
            r#"{"jsonrpc":"2.0","id":2,"method":"resources/list"}"#,
        )
        .unwrap();
        assert!(res.contains("-32601"), "{res}");
    }
}
