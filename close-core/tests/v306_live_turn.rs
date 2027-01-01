//! v3.0.6 M1/M3 — a REAL turn against a scripted OpenAI-compatible endpoint.
//!
//! The unit tests prove the pieces; this proves the MECHANISM end to end: a real
//! Agent, a real OpenAIProvider over real HTTP, a real tool call, and the request
//! bodies the server actually received as the raw evidence.
//!
//! Round 1: the model calls context_checkpoint with the four sections that
//! AgentFold §3.3 / HiAgent §3.2 ask a fold to carry.
//! Round 2: the model answers. The request body of round 2 is the measurement:
//! the filler transcript is GONE, the model's Conclusion is present, and the
//! checkpoint message sits at the END of the messages array — not at the head.
//!
//! Run with --nocapture: the bodies are printed verbatim, so the before/after
//! comparison is in the log rather than in an assertion only.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use close_core::agent::{Agent, AgentConfig};
use close_core::openai_provider::{OpenAIConfig, OpenAIProvider};
use close_core::provider::{ChatMessage, ProviderRegistry};
use close_core::tool::ToolRegistry;
use serde_json::{json, Value};

/// The fact that must survive the fold, in the model's own words.
const FACT: &str = "\u{914d}\u{7f6e}\u{5b58} SQLite\u{ff0c}\u{7aef}\u{53e3} 5432\u{ff0c}\u{4e0d}\u{8981}\u{7528} JSON \u{6587}\u{4ef6}";

struct Fake {
    base: String,
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl Fake {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&bodies);
        std::thread::spawn(move || {
            for incoming in listener.incoming() {
                let Ok(mut stream) = incoming else { break };
                let mut raw = Vec::new();
                let mut buf = [0u8; 8192];
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..pos]).to_lowercase();
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        if raw.len() >= pos + 4 + len {
                            break;
                        }
                    }
                }
                let body: Value = serde_json::from_slice(
                    &raw[raw
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|p| p + 4)
                        .unwrap_or(0)..],
                )
                .unwrap_or(Value::Null);
                seen.lock().unwrap().push(body.clone());

                let saw_checkpoint = body["messages"]
                    .as_array()
                    .map(|ms| {
                        ms.iter().any(|m| {
                            m["role"] == "tool"
                                && m["content"]
                                    .as_str()
                                    .map(|c| c.contains("checkpoint recorded"))
                                    .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false);

                let payload = if saw_checkpoint {
                    json!({
                        "id": "chatcmpl-2",
                        "object": "chat.completion",
                        "created": 0,
                        "model": "fake-model",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "folded, carrying on"},
                            "finish_reason": "stop"
                        }],
                        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                    })
                } else {
                    json!({
                        "id": "chatcmpl-1",
                        "object": "chat.completion",
                        "created": 0,
                        "model": "fake-model",
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": "",
                                "tool_calls": [{
                                    "id": "call-fold",
                                    "type": "function",
                                    "function": {
                                        "name": "context_checkpoint",
                                        "arguments": json!({
                                            "done": "ported the config loader and its tests",
                                            "conclusion": FACT,
                                            "next": "wire the loader into boot",
                                            "must_keep": [FACT, "close-core/src/config.rs"]
                                        }).to_string()
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                    })
                };
                let text = payload.to_string();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    text.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(text.as_bytes());
                let _ = stream.flush();
            }
        });
        Fake { base: format!("http://127.0.0.1:{port}"), bodies }
    }
}

#[test]
fn a_model_written_checkpoint_folds_a_real_turn_and_lands_at_the_tail() {
    let fake = Fake::start();
    let providers = Arc::new(ProviderRegistry::new());
    providers
        .register(
            OpenAIProvider::new(OpenAIConfig {
                id: "fake".into(),
                base_url: fake.base.clone(),
                api_key: Some("test".into()),
                model: "fake-model".into(),
                timeout_secs: 10,
                max_retries: 0, extra_headers: Vec::new() })
            .expect("provider"),
        );
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.write();
        close_core::tools::register_builtins(&reg);
    }
    let dir = tempfile::tempdir().expect("tempdir");
    close_core::sandbox::set_workspace(dir.path());
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            max_steps: 4,
            provider_id: "fake".into(),
            wire_api: "openai".into(),
            context_window: 8_000,
            cwd: dir.path().to_string_lossy().to_string(),
            task_id: "e2e-m1".into(),
            session_id: "e2e-m1".into(),
            intercept: close_core::intercept::InterceptMode::Off,
            ..Default::default()
        },
    );

    let mut history = vec![
        ChatMessage::system("you are a coding agent"),
        ChatMessage::user("port the config loader"),
    ];
    let filler = "x".repeat(400);
    for i in 0..24 {
        history.push(ChatMessage::assistant(format!("step {i} {filler}")));
        history.push(ChatMessage::tool(
            format!("call-{i}"),
            "read_file".to_string(),
            format!("line {i} {filler}"),
        ));
    }

    let outcome = agent.run_from(history, None).expect("the turn must complete");

    let bodies = fake.bodies.lock().unwrap().clone();
    println!();
    println!("=== requests the endpoint received: {} ===", bodies.len());
    for (i, b) in bodies.iter().enumerate() {
        let msgs = b["messages"].as_array().cloned().unwrap_or_default();
        println!();
        println!("--- request {} ({}) ---", i + 1, if i == 0 { "before the fold" } else { "after the fold" });
        println!("messages: {}", msgs.len());
        for (j, m) in msgs.iter().enumerate() {
            let role = m["role"].as_str().unwrap_or("");
            let content = m["content"].as_str().unwrap_or("");
            let head: String = content.chars().take(120).collect();
            println!("  [{j}] {role}: {head}");
        }
    }

    assert!(bodies.len() >= 2, "a two-step turn needs two requests, got {}", bodies.len());
    let after = &bodies[bodies.len() - 1];
    let msgs = after["messages"].as_array().expect("messages array");

    let joined: String = msgs
        .iter()
        .map(|m| m["content"].as_str().unwrap_or("").to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("SQLite") && joined.contains("5432"),
        "the model's checkpoint facts must survive the fold"
    );
    assert!(
        joined.contains("ported the config loader"),
        "the model's done section must survive"
    );
    // The fold really removed the old stretch: the kept window survives, but
    // the oldest is gone. v4.0.0 note: the fixed per-request surface (61 exposed
    // tools + prompt) is larger than 3.1.1's, so against the same 8_000-token
    // window the ladder keeps the two most recent steps (22, 23) instead of
    // three (21..23). The contract — recent window kept, oldest folded — holds.
    assert!(
        joined.contains("step 22") && joined.contains("step 23"),
        "the kept window must survive the fold"
    );
    assert!(
        !joined.contains("step 0 "),
        "the folded transcript must be gone, not merely summarised beside"
    );

    // M3: on the wire the checkpoint must NOT be inside the leading system
    // message (that is the position the provider would pin it to), and it must
    // come BEFORE the newest turn — summaries first, latest interaction last
    // (AgentFold §3.2).
    let system_text = msgs[0]["content"].as_str().unwrap_or("");
    assert!(
        !system_text.contains("[compacted]"),
        "the checkpoint must not be merged into the head system prompt"
    );
    let at = msgs
        .iter()
        .position(|m| {
            m["content"]
                .as_str()
                .map(|c| c.contains("[compacted]"))
                .unwrap_or(false)
        })
        .expect("a checkpoint message must exist after a model-requested fold");
    println!();
    println!("checkpoint index {at} of {} messages", msgs.len());
    assert!(at >= 1, "the checkpoint cannot be the system prompt itself");
    assert!(
        at < msgs.len() - 1,
        "the checkpoint must precede the newest turn (index {at} of {})",
        msgs.len()
    );
    assert!(
        msgs[at]["role"] == "user",
        "the checkpoint travels as a user-role state note, which is the only role a provider keeps in place"
    );
    let _ = outcome;
}
