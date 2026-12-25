//! Tiny mock LSP server used by close-lsp's hermetic tests. Speaks
//! Content-Length framed JSON-RPC and answers initialize / workspace/symbol /
//! textDocument/references.
//!
//! Test-only knobs, all env driven and all off by default:
//! * `CLOSE_LSP_MOCK_LOG` -- append every received method name to that file, so a
//!   test can assert which requests/notifications the client actually sent.
//! * `CLOSE_LSP_MOCK_DIE_ON` -- die instead of answering a `workspace/symbol`
//!   query equal to this value, which models a crashed server (both pipes close).
//! * `CLOSE_LSP_MOCK_IGNORE_SHUTDOWN` -- accept `shutdown` but never answer it, to
//!   prove that the client's shutdown wait is bounded.
//! * `CLOSE_LSP_MOCK_INDENTED=1` -- report the definition at character 4 and
//!   answer `textDocument/references` only when queried at character 4.
//! * `CLOSE_LSP_MOCK_NO_CHAR=1` -- omit `range.start.character` from the
//!   definition and answer no references (models an untrusted column).
//! * `CLOSE_LSP_MOCK_DEF_URI` -- override the definition URI (for a real file).

use std::io::{BufReader, Write};

use serde_json::{json, Value};

fn log_method(log: Option<&str>, method: &str) {
    let Some(path) = log else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{method}");
        let _ = f.flush();
    }
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).map(|v| v == "1").unwrap_or(false)
}

fn main() {
    let log = std::env::var("CLOSE_LSP_MOCK_LOG").ok();
    let log = log.as_deref().filter(|p| !p.trim().is_empty());
    let die_on = std::env::var("CLOSE_LSP_MOCK_DIE_ON").ok();
    let indented = env_flag("CLOSE_LSP_MOCK_INDENTED");
    let no_char = env_flag("CLOSE_LSP_MOCK_NO_CHAR");
    let def_uri = std::env::var("CLOSE_LSP_MOCK_DEF_URI")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| "file:///mock/def.rs".to_string());

    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut stdout = std::io::stdout();
    while let Ok(Some(msg)) = close_lsp::read_frame(&mut reader) {
        let v: Value = match serde_json::from_str(&msg) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
        log_method(log, method);
        let id = v.get("id").cloned();
        let reply = match method {
            "initialize" => Some(json!({ "capabilities": {} })),
            "workspace/symbol" => {
                let q = v.get("params").and_then(|p| p.get("query")).and_then(|x| x.as_str()).unwrap_or("sym");
                if die_on.as_deref() == Some(q) {
                    // Crash model: leave the query unanswered and close the pipes.
                    std::process::exit(0);
                }
                let start = if no_char {
                    json!({ "line": 2 })
                } else {
                    json!({ "line": 2, "character": if indented { 4 } else { 0 } })
                };
                Some(json!([
                    { "name": q, "kind": 12,
                      "location": { "uri": def_uri, "range": { "start": start } } }
                ]))
            }
            "textDocument/references" => {
                if no_char {
                    Some(json!([]))
                } else {
                    let asked_char = v
                        .pointer("/params/position/character")
                        .and_then(|c| c.as_u64())
                        .unwrap_or(0);
                    if indented && asked_char != 4 {
                        Some(json!([]))
                    } else {
                        Some(json!([
                            { "uri": def_uri, "range": { "start": { "line": 2, "character": 0 } } },
                            { "uri": "file:///mock/use.rs", "range": { "start": { "line": 7, "character": 4 } } }
                        ]))
                    }
                }
            }
            "shutdown" if env_flag("CLOSE_LSP_MOCK_IGNORE_SHUTDOWN") => None,
            "shutdown" => Some(json!(null)),
            "exit" => break,
            _ => None, // notifications (initialized/didOpen/didChange) have no id -> no reply
        };
        if let (Some(id), Some(result)) = (id, reply) {
            let resp = json!({ "jsonrpc": "2.0", "id": id, "result": result });
            let _ = close_lsp::write_frame(&mut stdout, &resp.to_string());
        }
    }
}
