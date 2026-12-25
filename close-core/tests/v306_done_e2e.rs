//! v3.0.6 — the completion marker is a STOP, proven on the real loop.
//!
//! The user's report in one sentence: the model printed the completion marker
//! and the harness kept working — it issued another model request and kept
//! running tools. Two things must therefore be true, and this file pins both
//! against the SHIPPING path (real HTTP, real SSE, real provider, real agent
//! loop, real builtin tool):
//!
//!   1. a reply that carries the marker ends the turn BEFORE another model
//!      request is made — the scripted endpoint below counts requests, and one
//!      request is the whole budget for the turn;
//!   2. a reply that carries the marker AND asks for a tool is refused by name
//!      (visible in the answer and in the evidence), not executed, and not
//!      followed by another round.
//!
//! A third case pins where a Stop leaves the half-written answer: the text that
//! had already streamed is returned as the turn's answer instead of vanishing.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use close_core::agent::{Agent, AgentConfig};
use close_core::openai_provider::{OpenAIConfig, OpenAIProvider};
use close_core::provider::ProviderRegistry;
use close_core::tool::ToolRegistry;

/// CLOSE_CODE_DATA_DIR is process-global, so the two turns below must not run
/// at the same time: without this lock they would swap each other's data root.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn write_chunk(stream: &mut TcpStream, body: &str) {
    let _ = stream.write_all(format!("{:x}\r\n{}\r\n", body.len(), body).as_bytes());
}

fn begin_sse(stream: &mut TcpStream) -> bool {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    stream.write_all(head.as_bytes()).is_ok()
}

fn end_sse(stream: &mut TcpStream) {
    write_chunk(stream, "data: [DONE]\n\n");
    let _ = stream.write_all(b"0\r\n\r\n");
}

/// One SSE response carrying `payloads` in order, then the stream terminator.
fn respond_sse(stream: &mut TcpStream, payloads: &[String]) {
    if !begin_sse(stream) {
        return;
    }
    for p in payloads {
        write_chunk(stream, &format!("data: {p}\n\n"));
    }
    end_sse(stream);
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

fn text_payload(text: &str) -> String {
    format!(
        "{{\"id\":\"chatcmpl\",\"object\":\"chat.completion\",\"created\":1,\"model\":\"fake\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":{body}}},\"finish_reason\":\"stop\"}}]}}",
        body = serde_json::to_string(text).unwrap(),
    )
}

fn tool_call_payload(id: &str, name: &str, args: &str) -> String {
    format!(
        "{{\"id\":\"chatcmpl\",\"object\":\"chat.completion\",\"created\":1,\"model\":\"fake\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"tool_calls\":[{{\"index\":0,\"id\":\"{id}\",\"type\":\"function\",\"function\":{{\"name\":\"{name}\",\"arguments\":{args_json}}}}}]}},\"finish_reason\":\"tool_calls\"}}]}}",
        args_json = serde_json::to_string(args).unwrap(),
    )
}

/// A loopback OpenAI-compatible endpoint that answers the first request with
/// `first`, every later request with `after`, and records every request body.
///
/// `stop_after_first_chunk`: when present, the first reply writes ONE content
/// chunk, then flips this flag, then finishes — the deterministic "the user hit
/// Stop while the answer was streaming" shape.
struct Scripted {
    base: String,
    bodies: Arc<Mutex<Vec<String>>>,
    hits: Arc<AtomicUsize>,
}

impl Scripted {
    fn start(first: Vec<String>, after: Vec<String>, stop_after_first_chunk: Option<Arc<AtomicBool>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let hits = Arc::new(AtomicUsize::new(0));
        let b = Arc::clone(&bodies);
        let h = Arc::clone(&hits);
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut stream) = conn else { break };
                let Some(body) = read_request(&mut stream) else { continue };
                let idx = h.fetch_add(1, Ordering::SeqCst);
                b.lock().unwrap().push(body);
                let payloads = if idx == 0 { first.clone() } else { after.clone() };
                match (idx, &stop_after_first_chunk) {
                    (0, Some(flag)) => {
                        if !begin_sse(&mut stream) {
                            continue;
                        }
                        if let Some(p) = payloads.first() {
                            write_chunk(&mut stream, &format!("data: {p}\n\n"));
                        }
                        // Give the client time to parse the chunk we just wrote,
                        // then Stop. Whatever it parsed is the turn's answer.
                        std::thread::sleep(std::time::Duration::from_millis(120));
                        flag.store(true, Ordering::SeqCst);
                        std::thread::sleep(std::time::Duration::from_millis(150));
                        end_sse(&mut stream);
                    }
                    _ => respond_sse(&mut stream, &payloads),
                }
            }
        });
        Self { base: format!("http://127.0.0.1:{port}/v1"), bodies, hits }
    }
}

fn scratch_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("close_done_e2e_{tag}_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn agent_for(server: &Scripted, scratch: &std::path::Path, cancel: Option<Arc<AtomicBool>>) -> Agent {
    let provider = OpenAIProvider::new(OpenAIConfig {
        id: "fake".into(),
        base_url: server.base.clone(),
        api_key: Some("test-key".into()),
        model: "fake-model".into(),
        timeout_secs: 30,
        max_retries: 0, extra_headers: Vec::new() })
    .expect("provider builds");
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(provider);
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.read();
        close_core::tools::register_builtins(&reg);
    }
    let mut agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "fake".into(),
            max_steps: 8,
            cwd: scratch.to_string_lossy().to_string(),
            trust_mode: true,
            read_only: false,
            session_id: "e2e-done-session".into(),
            task_id: "e2e-done-task".into(),
            journal_enabled: false,
            ..Default::default()
        },
    );
    if let Some(flag) = cancel {
        agent = agent.with_cancel(flag);
    }
    agent
}

/// THE iron proof: a marker-bearing reply is the LAST model request of the turn.
#[test]
fn done_marker_ends_the_turn_before_any_second_model_request() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = scratch_dir("marker");
    std::env::set_var("CLOSE_CODE_DATA_DIR", scratch.join("data"));
    std::fs::create_dir_all(scratch.join("data")).unwrap();
    let target = scratch.join("a.txt");
    std::fs::write(&target, "hello\n").unwrap();
    let target_s = target.to_string_lossy().to_string();

    // Reply #1: a completed answer that ALSO asks for a tool — the exact shape
    // that used to run the tool and start another round.
    let first = vec![
        text_payload("\u{5de5}\u{4f5c}\u{5b8c}\u{6210}\u{3002}\n[DONE]"),
        tool_call_payload(
            "call_0",
            "read_file",
            &format!("{{\"path\":{}}}", serde_json::to_string(&target_s).unwrap()),
        ),
    ];
    // Reply #2+ would exist only if the bug came back.
    let after = vec![text_payload("should never be requested\n[DONE]")];
    let server = Scripted::start(first, after, None);
    let agent = agent_for(&server, &scratch, None);

    let outcome = agent.run("\u{628a} a.txt \u{8bfb}\u{4e00}\u{4e0b}\u{7136}\u{540e}\u{6536}\u{5c3e}").expect("the turn must run");

    std::thread::sleep(std::time::Duration::from_millis(300));
    let bodies = server.bodies.lock().unwrap().clone();
    let hits = server.hits.load(Ordering::SeqCst);

    println!("---- model requests the endpoint received: {hits} ----");
    for (i, b) in bodies.iter().enumerate() {
        let head: String = b.chars().take(160).collect();
        println!("request #{i}: {head}");
    }
    println!("---- answer ----\n{}", outcome.answer);
    println!("---- evidence notes: {:?} ----", outcome.evidence.notes);

    assert_eq!(
        hits, 1,
        "a reply carrying the completion marker must be the LAST request (saw {hits})"
    );
    assert_eq!(outcome.model_calls, 1, "one round, one request");
    assert_eq!(
        outcome.tool_calls, 0,
        "the tool requested after the marker must not run"
    );
    assert_eq!(outcome.ended_by, "marker", "the marker closed the turn");
    assert!(
        outcome.answer.contains("all were refused")
            && outcome.answer.contains("read_file"),
        "the refusal must be visible in the answer: {:?}",
        outcome.answer
    );
    assert!(
        outcome
            .evidence
            .notes
            .iter()
            .any(|n| n.contains("refused 1 tool call")),
        "the refusal must be recorded: {:?}",
        outcome.evidence.notes
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// A Stop while the answer is streaming keeps what had already arrived. The turn
/// is `cancelled`, and the half-written text is the turn's answer — not dropped,
/// not replaced by the user's input.
#[test]
fn a_cancelled_turn_returns_the_text_that_had_already_streamed() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = scratch_dir("cancel");
    std::env::set_var("CLOSE_CODE_DATA_DIR", scratch.join("data"));
    std::fs::create_dir_all(scratch.join("data")).unwrap();

    let flag = Arc::new(AtomicBool::new(false));
    let first = vec![text_payload("\u{6b63}\u{5728}\u{6539}\u{7b2c}\u{4e09}\u{4e2a}\u{6587}\u{4ef6}\u{7684}\u{4e2d}\u{9014}")];
    let after = vec![text_payload("unreachable\n[DONE]")];
    let server = Scripted::start(first, after, Some(Arc::clone(&flag)));
    let agent = agent_for(&server, &scratch, Some(Arc::clone(&flag)));

    let outcome = agent.run("\u{7ee7}\u{7eed}\u{6539}\u{6587}\u{4ef6}").expect("the turn must end, not error");
    println!(
        "---- cancelled: {} ----\n---- partial answer: {:?} ----",
        outcome.cancelled, outcome.answer
    );
    assert!(outcome.cancelled, "the turn must report cancelled");
    assert_eq!(outcome.terminal.as_wire(), "cancelled");
    assert!(
        outcome.answer.contains("\u{6b63}\u{5728}\u{6539}\u{7b2c}\u{4e09}\u{4e2a}\u{6587}\u{4ef6}\u{7684}\u{4e2d}\u{9014}"),
        "the text that streamed before Stop must survive: {:?}",
        outcome.answer
    );
    assert!(
        !outcome.answer.contains("unreachable"),
        "Stop must not be followed by another model answer: {:?}",
        outcome.answer
    );
    let _ = std::fs::remove_dir_all(&scratch);
}
