//! W1 SSE evidence: a minimal in-process **SSE MCP server** (axum, bound to
//! 127.0.0.1 on a random port) driven through the real `SseTransport` + client.
//!
//! Full loop asserted here: server start → connect (endpoint event) →
//! `initialize` → `tools/list` → tool registered → appears in the generated
//! manual/tool reference → invoked through the tool registry (the same path the
//! agent uses; file-writing MCP tools' side effects are remote and not
//! host-journaled). Run with `--nocapture` for the printed evidence lines.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Router;
use futures_util::stream::Stream;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio_stream::wrappers::ReceiverStream;

type Sessions = Arc<Mutex<HashMap<String, tokio::sync::mpsc::Sender<String>>>>;

#[derive(Clone)]
struct App {
    sessions: Sessions,
}

fn rpc_handle(v: &Value) -> Value {
    let id = v.get("id").cloned().unwrap_or(Value::Null);
    let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let result = match method {
        "initialize" => json!({ "protocolVersion": "2025-06-18", "capabilities": { "tools": {} } }),
        "tools/list" => json!({ "tools": [ {
            "name": "sse_echo", "description": "echo text over SSE",
            "inputSchema": { "type": "object", "properties": { "t": { "type": "string" } }, "required": ["t"] }
        } ] }),
        "tools/call" => {
            let t = v.pointer("/params/arguments/t").and_then(|x| x.as_str()).unwrap_or("").to_string();
            json!({ "content": [ { "type": "text", "text": format!("sse:{t}") } ], "isError": false })
        }
        _ => return json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
    };
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

async fn sse_handler(State(app): State<App>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let sid = uuid::Uuid::new_v4().to_string();
    let (tx, rx) = tokio::sync::mpsc::channel::<String>(64);
    app.sessions.lock().unwrap().insert(sid.clone(), tx);
    let endpoint = format!("/messages?sessionId={sid}");
    let first = futures_util::stream::once(async move {
        Ok(Event::default().event("endpoint").data(endpoint))
    });
    let rest = ReceiverStream::new(rx)
        .map(|msg| Ok::<Event, Infallible>(Event::default().event("message").data(msg)));
    Sse::new(first.chain(rest)).keep_alive(KeepAlive::default())
}

async fn messages_handler(
    State(app): State<App>,
    Query(q): Query<HashMap<String, String>>,
    body: String,
) -> impl IntoResponse {
    let sid = q.get("sessionId").cloned().unwrap_or_default();
    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    // Notifications (no id) get no response.
    if v.get("id").is_some() {
        let resp = rpc_handle(&v).to_string();
        // Clone the sender OUT of the lock so the guard is dropped before await.
        let tx = app.sessions.lock().unwrap().get(&sid).cloned();
        if let Some(tx) = tx {
            let _ = tx.send(resp).await;
        }
    }
    axum::http::StatusCode::ACCEPTED
}

/// Start the mock SSE server on 127.0.0.1:0; return its base URL.
fn start_server() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let app = App { sessions: Arc::new(Mutex::new(HashMap::new())) };
    let router = Router::new()
        .route("/sse", get(sse_handler))
        .route("/messages", post(messages_handler))
        .with_state(app);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        rt.block_on(async move {
            listener.set_nonblocking(true).ok();
            let l = tokio::net::TcpListener::from_std(listener).expect("tcp");
            axum::serve(l, router).await.expect("serve");
        });
    });
    format!("http://{addr}/sse")
}

#[test]
fn sse_full_loop_server_to_registry_to_docs_to_call() {
    use std::sync::Arc as StdArc;
    use close_core::tool::ToolRegistry;

    let url = start_server();
    println!("W1-SSE: server at {url}");

    let transport = close_mcp::client::SseTransport::connect(&url).expect("sse connect");
    let mut client = close_mcp::client::McpClient::new(Box::new(transport), "sse-mock");
    client.initialize().expect("initialize");

    let tools = client.list_tools().expect("tools/list");
    println!("W1-SSE: tools/list -> {:?}", tools.iter().map(|t| &t.name).collect::<Vec<_>>());
    assert!(tools.iter().any(|t| t.name == "sse_echo"), "tool not listed");

    // Register exactly as register_from_config does.
    let reg = ToolRegistry::new();
    let shared = StdArc::new(Mutex::new(client));
    for def in &tools {
        reg.register(close_mcp::tool::McpTool::new("sse-mock", def, shared.clone()));
    }
    assert!(reg.has("mcp__sse-mock__sse_echo"), "tool not registered");

    // Appears in the generated manual/tool reference.
    close_core::tool_docs::set_from_registry(&reg);
    let docs = close_core::tool_docs::tool_reference_or_default();
    assert!(docs.contains("mcp__sse-mock__sse_echo"), "not in generated docs");
    println!("W1-SSE: registered + present in generated tool reference");

    // Invoked through the registry (the agent's execution path).
    let out = reg
        .execute("mcp__sse-mock__sse_echo", json!({ "t": "hello sse" }), "call-1")
        .expect("execute");
    println!("W1-SSE: call result = {:?}", out.output);
    assert!(out.success && out.output.contains("sse:hello sse"), "bad call result: {:?}", out.output);
}
