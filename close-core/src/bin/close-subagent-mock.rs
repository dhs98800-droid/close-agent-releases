//! Mock external sub-agent CLI used only by tests (CARGO_BIN_EXE).
//! Protocol is selected from argv: -p/--output-format (stream-json CLI),
//! app-server --stdio, acp, or agent-sdk. Scenario is read from
//! CLOSE_SUBAGENT_MOCK_SCENARIO: ok | limit | fail | hang | permission | refuse.
//! When CLOSE_SUBAGENT_MOCK_RECORD points at a file, received lines are appended.

use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

use serde_json::{json, Value};

fn scenario() -> String {
    std::env::var("CLOSE_SUBAGENT_MOCK_SCENARIO").unwrap_or_else(|_| "ok".into())
}

fn record(line: &str) {
    if let Ok(path) = std::env::var("CLOSE_SUBAGENT_MOCK_RECORD") {
        if !path.trim().is_empty() {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{line}");
            }
        }
    }
}

fn out(v: &Value) {
    println!("{}", v);
    let _ = std::io::stdout().flush();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    record(&format!("argv:{}", args.join(" ")));
    if args.iter().any(|a| a == "app-server") {
        run_app_server();
    } else if args.iter().any(|a| a == "acp") {
        run_acp();
    } else if args.iter().any(|a| a == "agent-sdk") {
        run_agent_sdk();
    } else {
        run_stream_json(&args);
    }
}

fn run_stream_json(args: &[String]) {
    let prompt = args
        .windows(2)
        .find(|w| w[0] == "-p")
        .map(|w| w[1].clone())
        .unwrap_or_default();
    record(&format!("prompt:{prompt}"));
    let sc = scenario();
    out(&json!({"type":"system","subtype":"init","session_id":"mock-stream-json"}));
    if sc == "hang" {
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    if sc == "limit" {
        out(&json!({"type":"result","subtype":"error_max_turns","is_error":true,"result":"","errors":["max turns"]}));
        return;
    }
    if sc == "fail" {
        out(&json!({"type":"result","subtype":"error_during_execution","is_error":true,"result":"","errors":["boom"]}));
        return;
    }
    out(&json!({"type":"assistant","message":{"content":[{"type":"text","text":"stream-json working"}]}}));
    out(&json!({"type":"result","subtype":"success","is_error":false,"result":format!("stream-json:{prompt}"),"num_turns":1}));
}

fn read_line(reader: &mut BufReader<std::io::StdinLock>) -> Option<Value> {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => serde_json::from_str(line.trim()).ok(),
    }
}

fn run_app_server() {
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let sc = scenario();
    while let Some(req) = read_line(&mut reader) {
        record(&req.to_string());
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        match req.get("method").and_then(Value::as_str).unwrap_or("") {
            "initialize" => out(&json!({"jsonrpc":"2.0","id":id,"result":{"serverInfo":{"name":"appserver-mock"}}})),
            "thread/start" => out(&json!({"jsonrpc":"2.0","id":id,"result":{"thread":{"id":"thr_mock"}}})),
            "turn/start" => {
                let prompt = req["params"]["input"][0]["text"].as_str().unwrap_or("").to_string();
                out(&json!({"jsonrpc":"2.0","id":id,"result":{"turn":{"id":"turn_mock"}}}));
                if sc == "hang" {
                    std::thread::sleep(Duration::from_secs(30));
                    return;
                }
                if sc == "fail" {
                    out(&json!({"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"status":"failed"}}}));
                    return;
                }
                out(&json!({"jsonrpc":"2.0","method":"item/completed","params":{"item":{"type":"agentMessage","text":format!("app-server:{prompt}")}}}));
                out(&json!({"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"status":"completed"}}}));
                return;
            }
            _ => {}
        }
    }
}

fn run_acp() {
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let sc = scenario();
    while let Some(req) = read_line(&mut reader) {
        record(&req.to_string());
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        match req.get("method").and_then(Value::as_str).unwrap_or("") {
            "initialize" => out(&json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":1,"agentCapabilities":{}}})),
            "session/new" => out(&json!({"jsonrpc":"2.0","id":id,"result":{"sessionId":"sess_mock"}})),
            "session/prompt" => {
                let prompt = req["params"]["prompt"][0]["text"].as_str().unwrap_or("").to_string();
                let sid = req["params"]["sessionId"].as_str().unwrap_or("sess_mock").to_string();
                if sc == "permission" || sc == "refuse" {
                    out(&json!({"jsonrpc":"2.0","id":100,"method":"session/request_permission","params":{
                        "sessionId": sid,
                        "toolCall": {"toolCallId":"call_1","title":"Do a thing","kind":"execute"},
                        "options": [
                            {"optionId":"allow-1","kind":"allow_once","name":"Allow"},
                            {"optionId":"reject-1","kind":"reject_once","name":"Reject"}
                        ]
                    }}));
                    if let Some(reply) = read_line(&mut reader) {
                        record(&reply.to_string());
                    }
                }
                if sc == "hang" {
                    std::thread::sleep(Duration::from_secs(30));
                    return;
                }
                out(&json!({"jsonrpc":"2.0","method":"session/update","params":{
                    "sessionId": sid,
                    "update": {"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":format!("acp:{prompt}")}}
                }}));
                let stop = if sc == "refuse" { "refusal" } else { "end_turn" };
                out(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":stop}}));
                return;
            }
            _ => out(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"unknown"}})),
        }
    }
}

fn run_agent_sdk() {
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let sc = scenario();
    while let Some(req) = read_line(&mut reader) {
        record(&req.to_string());
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        match req.get("method").and_then(Value::as_str).unwrap_or("") {
            "initialize" => out(&json!({"jsonrpc":"2.0","id":id,"result":{"sessionId":"sess_agent_sdk"}})),
            "session/prompt" => {
                let prompt = req["params"]["prompt"][0]["text"].as_str().unwrap_or("").to_string();
                if sc == "hang" {
                    std::thread::sleep(Duration::from_secs(30));
                    return;
                }
                if sc == "fail" {
                    out(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"error"}}));
                    return;
                }
                if sc == "limit" {
                    out(&json!({"jsonrpc":"2.0","method":"session/event","params":{"event":{"type":"turn/end","data":{"reason":{"kind":"max-tokens"}}}}}));
                    out(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"max-tokens"}}));
                    return;
                }
                out(&json!({"jsonrpc":"2.0","method":"session/event","params":{"event":{"type":"assistant/delta","data":{"text":"agent-sdk:"}}}}));
                out(&json!({"jsonrpc":"2.0","method":"session/event","params":{"event":{"type":"assistant/delta","data":{"text":prompt}}}}));
                out(&json!({"jsonrpc":"2.0","method":"session/event","params":{"event":{"type":"turn/end","data":{"reason":{"kind":"completed"}}}}}));
                out(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"completed"}}));
                return;
            }
            _ => {}
        }
    }
}
