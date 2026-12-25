//! v3.0.6 — end-to-end proof that a read-only loop is caught on the REAL loop.
//!
//! This test is deliberately written against OBSERVABLE behaviour only:
//!
//!   * a scripted OpenAI-compatible endpoint (real HTTP, real SSE) answers every
//!     model call, so the provider, the wire parser and the agent loop are the
//!     shipping ones;
//!   * the tool is the real read_file builtin reading a real file;
//!   * the assertion is on what the MODEL received (the request bodies the fake
//!     endpoint saw) and on the readable session-state line a human can check.
//!
//! It fails on 3.0.5 for the reason the review names: the loop breaker only
//! looked at write_file/edit_file/delete_file, so six identical reads of an
//! unchanged file produced no warning at all.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use close_core::agent::{Agent, AgentConfig};
use close_core::openai_provider::{OpenAIConfig, OpenAIProvider};
use close_core::provider::ProviderRegistry;
use close_core::tool::ToolRegistry;

/// One chunked SSE event, framed as Transfer-Encoding: chunked.
fn write_chunk(stream: &mut TcpStream, body: &str) {
    let _ = stream.write_all(format!("{:x}\r\n{}\r\n", body.len(), body).as_bytes());
}

fn respond_sse(stream: &mut TcpStream, payload: &str) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    write_chunk(stream, &format!("data: {payload}\n\n"));
    write_chunk(stream, "data: [DONE]\n\n");
    let _ = stream.write_all(b"0\r\n\r\n");
}

fn read_request(stream: &mut TcpStream) -> Option<String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let len = head
                .lines()
                .find_map(|l| {
                    let l = l.to_ascii_lowercase();
                    l.strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            let start = pos + 4;
            while buf.len() < start + len {
                let n = stream.read(&mut tmp).ok()?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            return Some(String::from_utf8_lossy(&buf[start..]).to_string());
        }
    }
}

fn tool_call_payload(id: &str, name: &str, args: &str) -> String {
    format!(
        "{{\"id\":\"chatcmpl\",\"object\":\"chat.completion\",\"created\":1,\"model\":\"fake\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"tool_calls\":[{{\"index\":0,\"id\":\"{id}\",\"type\":\"function\",\"function\":{{\"name\":\"{name}\",\"arguments\":{args_json}}}}}]}},\"finish_reason\":\"tool_calls\"}}]}}",
        args_json = serde_json::to_string(args).unwrap(),
    )
}

fn text_payload(text: &str) -> String {
    format!(
        "{{\"id\":\"chatcmpl\",\"object\":\"chat.completion\",\"created\":1,\"model\":\"fake\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":{body}}},\"finish_reason\":\"stop\"}}]}}",
        body = serde_json::to_string(text).unwrap(),
    )
}

#[test]
fn six_identical_reads_are_reported_to_the_model_and_to_session_state() {
    let scratch = std::env::temp_dir().join(format!("close_loop_e2e_{}", std::process::id()));
    std::fs::remove_dir_all(&scratch).ok();
    std::fs::create_dir_all(&scratch).unwrap();
    let data_dir = scratch.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    // tests-only redirect of the app data root (paths.rs documents this hook).
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data_dir);

    let target = scratch.join("a.rs");
    std::fs::write(&target, "fn answer() -> u32 { 42 }\n").unwrap();
    let target_s = target.to_string_lossy().to_string();

    // 6 identical reads, then a closing answer. Six is above both the detector
    // threshold (4) and any legitimate confirmation read (1-3).
    let reads = 6usize;
    let mut script: Vec<String> = (0..reads)
        .map(|i| {
            tool_call_payload(
                &format!("call_{i}"),
                "read_file",
                &format!("{{\"path\":{}}}", serde_json::to_string(&target_s).unwrap()),
            )
        })
        .collect();
    script.push(text_payload("finished\n[DONE]"));

    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let n = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    {
        let bodies = bodies.clone();
        let n = n.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let mut stream = match conn {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let Some(body) = read_request(&mut stream) else {
                    continue;
                };
                let idx = n.fetch_add(1, Ordering::SeqCst);
                bodies.lock().unwrap().push(body);
                let payload = script.get(idx).cloned().unwrap_or_else(|| text_payload("[DONE]"));
                respond_sse(&mut stream, &payload);
            }
        });
    }

    let provider = OpenAIProvider::new(OpenAIConfig {
        id: "fake".into(),
        base_url: format!("http://127.0.0.1:{port}/v1"),
        api_key: Some("test-key".into()),
        model: "fake-model".into(),
        timeout_secs: 120,
        max_retries: 0, extra_headers: Vec::new() })
    .expect("provider builds");
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(provider);
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.read();
        close_core::tools::register_builtins(&reg);
    }

    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "fake".into(),
            max_steps: reads + 4,
            cwd: scratch.to_string_lossy().to_string(),
            trust_mode: true,
            read_only: false,
            session_id: "e2e-loop-session".into(),
            task_id: "e2e-loop-task".into(),
            journal_enabled: false,
            ..Default::default()
        },
    );

    let outcome = agent.run("tell me what a.rs contains").expect("the turn must run");
    assert_eq!(outcome.tool_calls, reads, "every scripted read must actually run");

    let seen = bodies.lock().unwrap().clone();
    assert!(seen.len() >= reads, "the endpoint must have seen one request per round: {}", seen.len());

    // ── the model must have been TOLD, not silently retried ────────────────
    let notice = seen
        .iter()
        .find(|b| b.contains("loop") && b.contains("read_file"));
    assert!(
        notice.is_some(),
        "no request carried a loop notice. Requests seen: {:#?}",
        seen.iter().map(|b| b.chars().take(400).collect::<String>()).collect::<Vec<_>>()
    );
    let notice = notice.unwrap();
    assert!(
        notice.contains('4') || notice.contains('5'),
        "the notice must state how many times the road was tried: {notice}"
    );

    // The raw material a reviewer checks: what the model was told, and the
    // readable session line. Printed with --nocapture into the evidence log.
    let as_model_saw_it = seen
        .iter()
        .flat_map(|b| {
            let v: serde_json::Value = serde_json::from_str(b).unwrap_or_default();
            let msgs = v.get("messages").and_then(|m| m.as_array()).cloned().unwrap_or_default();
            msgs.into_iter()
                .filter_map(|m| m.get("content").and_then(|c| c.as_str()).map(|s| s.to_string()))
                .collect::<Vec<_>>()
        })
        .find(|c| c.contains("[loop]"))
        .expect("the [loop] message must be in a request body");
    println!("---- what the model received ----");
    println!("{as_model_saw_it}");

    // ── and the session state must carry a readable line ──────────────────
    let state = data_dir.join("loop_state").join("loop-e2e-loop-session.jsonl");
    assert!(state.exists(), "session state file missing at {}", state.display());
    let text = std::fs::read_to_string(&state).unwrap();
    assert!(text.contains("read_file"), "the state line must name the tool: {text}");
    assert!(
        text.contains("loop"),
        "the state line must say it is a loop, not a generic event: {text}"
    );
    println!("---- session state: {} ----", state.display());
    for line in text.lines().filter(|l| l.contains("\"loop\"")) {
        println!("{line}");
    }
    println!("---- tool calls executed: {} (scripted reads: {}) ----", outcome.tool_calls, reads);

    let _ = std::fs::remove_dir_all(&scratch);
}
