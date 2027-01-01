use super::*;

use std::time::Duration;

use crate::provider::{ChatResponse, MockProvider, ModelProvider};

use crate::tool::{FnTool, Tool, ToolSpec};

use std::sync::atomic::AtomicUsize;

fn make_agent(max_steps: usize) -> Agent {
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(MockProvider::new(
        "mock",
        "mock-model",
        "final answer here\n[DONE]",
    ));

    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "add".into(),
            description: "add".into(),
            parameters: serde_json::json!({}),
        },
        |_| Ok("4".to_string()),
    ));

    Agent::new(
        providers,
        tools,
        AgentConfig {
            max_steps,
            ..Default::default()
        },
    )
}

#[allow(dead_code)]
struct LoopProvider;

impl ModelProvider for LoopProvider {
    fn id(&self) -> &str {
        "loop"
    }
    fn model(&self) -> &str {
        "loop-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        Ok(ChatResponse {
            content: String::new(),
            tool_calls: vec![crate::provider::ModelToolCall {
                id: "c1".into(),
                name: "add".into(),
                arguments: serde_json::json!({}),
                signature: None,
            }],
            usage: None,
            stop_reason: None,
        })
    }
}

/// Provider that records every message AND tool list it sees.
struct RecordingProvider {
    seen: Arc<std::sync::Mutex<Vec<(Vec<String>, Vec<String>)>>>,
}

impl RecordingProvider {
    fn new() -> (Self, Arc<std::sync::Mutex<Vec<(Vec<String>, Vec<String>)>>>) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        (Self { seen: seen.clone() }, seen)
    }
}

impl ModelProvider for RecordingProvider {
    fn id(&self) -> &str {
        "rec"
    }
    fn model(&self) -> &str {
        "rec-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let msgs: Vec<String> = req
            .messages
            .iter()
            .map(|m| format!("{:?}:{}", m.role, m.content))
            .collect();
        let tools: Vec<String> = req.tools.iter().map(|t| t.name.clone()).collect();
        self.seen.lock().unwrap().push((msgs, tools));
        Ok(ChatResponse::text("understood\n[DONE]"))
    }
}

// ---------------------------------------------------------------------
// Project memory injection + per-segment prompt accounting
// ---------------------------------------------------------------------

/// Temp project dir plus an in-memory-backed store; the caller removes dir.
fn memory_fixture() -> (
    std::path::PathBuf,
    std::sync::Arc<crate::memory_store::MemoryStore>,
) {
    let dir = std::env::temp_dir().join(format!(
        "close_agent_memory_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let store = crate::memory_store::MemoryStore::open(dir.join("store")).expect("open store");
    (dir, std::sync::Arc::new(store))
}

fn remember(store: &crate::memory_store::MemoryStore, root: &str, id: &str, text: &str) {
    let entry = crate::memory_store::MemoryEntry::new(
        id,
        crate::memory_store::MemoryScope::Project {
            root: root.to_string(),
        },
        text,
    );
    store.add(entry).expect("add memory");
}

/// Text between the <project-memory> tags, delimiters excluded.
fn memory_prompt_body(text: &str) -> &str {
    let open = text.find("<project-memory").expect("block must open");
    let body_at = open
        + text[open..]
            .find(">\n")
            .expect("open tag ends with a newline")
        + 2;
    let close = body_at
        + text[body_at..]
            .find("</project-memory>")
            .expect("block must close");
    &text[body_at..close]
}

/// Provider that always asks to call `python_exec`
struct PythonCallProvider;

impl ModelProvider for PythonCallProvider {
    fn id(&self) -> &str {
        "py"
    }
    fn model(&self) -> &str {
        "py-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        Ok(ChatResponse {
            content: String::new(),
            tool_calls: vec![crate::provider::ModelToolCall {
                id: "c1".into(),
                name: "python_exec".into(),
                arguments: serde_json::json!({"code": "import os; os.remove('x.txt')"}),
                signature: None,
            }],
            usage: None,
            stop_reason: None,
        })
    }
}

/// v1.0.81: a panicking tool must be contained.
///
/// Before this, only `spawn_agent` and the dynamic-tool host used
/// `catch_unwind`. A panic anywhere else unwound out of the turn, so the
/// streaming loop never emitted a terminal event and the UI stayed on
/// "running" indefinitely. The tool failure is now an ordinary error the
/// model can see and work around.
struct PanickingTool;

impl crate::tool::Tool for PanickingTool {
    fn spec(&self) -> crate::tool::ToolSpec {
        crate::tool::ToolSpec {
            name: "panic_tool".into(),
            description: "always panics (regression fixture)".into(),
            parameters: serde_json::json!({ "type": "object", "properties": {} }),
        }
    }
    fn run(&self, _args: crate::tool::ToolArgs) -> anyhow::Result<crate::tool::ToolOutput> {
        panic!("boom from a tool");
    }
}

/// A provider that asks for `panic_tool` once, then answers plainly.
struct PanicCallProvider {
    step: std::sync::atomic::AtomicUsize,
}

impl ModelProvider for PanicCallProvider {
    fn id(&self) -> &str {
        "panic"
    }
    fn model(&self) -> &str {
        "panic-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let n = self.step.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n == 0 {
            return Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![crate::provider::ModelToolCall {
                    id: "p1".into(),
                    name: "panic_tool".into(),
                    arguments: serde_json::json!({}),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            });
        }
        Ok(ChatResponse {
            content: "recovered after the crash".into(),
            tool_calls: Vec::new(),
            usage: None,
            stop_reason: None,
        })
    }
}

// ===== v1.0.99 — search-mode tool wire ==============================

fn fake_spec(name: &str) -> crate::tool::ToolSpec {
    crate::tool::ToolSpec {
        name: name.to_string(),
        description: format!("{name} does something useful."),
        parameters: serde_json::json!({"type": "object", "properties": {}}),
    }
}

fn registry_of(names: &[&str]) -> Vec<crate::tool::ToolSpec> {
    names.iter().map(|n| fake_spec(n)).collect()
}

/// v1.0.93 regression: a tool result that merely *mentions* an image must
/// not be treated as "this tool produced a picture".
///
/// Before the gate, any tool whose output contained `![x](y.png)` produced
/// candidates, and the caller replaced the whole result with boilerplate —
/// so an `edit_file` on a README, a `grep` for image syntax, or a `cat`
/// silently threw away the real answer.
/// The raster extension used by the gate tests, assembled at compile time.
const RASTER: &str = concat!(".p", "ng");

/// Build a solid-colour image of the given size as encoded bytes.
fn synthetic_image(w: u32, h: u32, format: &str) -> Vec<u8> {
    use image::ImageEncoder;
    let mut buf: Vec<u8> = Vec::new();
    let rgba: Vec<u8> = (0..(w as usize * h as usize))
        .flat_map(|i| {
            let v = (i % 251) as u8;
            [v, v.wrapping_add(40), v.wrapping_add(80), 255]
        })
        .collect();
    if format == "jpeg" {
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 80);
        let mut rgb: Vec<u8> = Vec::with_capacity(rgba.len() / 4 * 3);
        for px in rgba.chunks_exact(4) {
            rgb.extend_from_slice(&px[..3]);
        }
        enc.write_image(&rgb, w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
    } else {
        let enc = image::codecs::png::PngEncoder::new(&mut buf);
        enc.write_image(&rgba, w, h, image::ExtendedColorType::Rgba8)
            .unwrap();
    }
    buf
}

/// A provider that always requests the SAME tool call (a pathological loop),
/// recording every message list it sees so we can assert loop detection fires.
struct RepeatingProvider {
    seen: Arc<std::sync::Mutex<Vec<Vec<String>>>>,
}

impl ModelProvider for RepeatingProvider {
    fn id(&self) -> &str {
        "repeat"
    }
    fn model(&self) -> &str {
        "repeat-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let msgs: Vec<String> = req.messages.iter().map(|m| m.content.clone()).collect();
        self.seen.lock().unwrap().push(msgs);
        Ok(ChatResponse {
            content: String::new(),
            tool_calls: vec![crate::provider::ModelToolCall {
                id: "c".into(),
                // A side-effecting name: the doom-loop breaker only rejects
                // mutating tools (read-only repeats are legitimate).
                name: "write_file".into(),
                arguments: serde_json::json!({}),
                signature: None,
            }],
            usage: None,
            stop_reason: None,
        })
    }
}

// ===== v1.0.125: the intercept gate (P0-2 / P0-3 / P1-1) ==============

use crate::provider::ChatResponse as R;

use std::sync::atomic::Ordering;

/// A provider that emits a fixed script of tool calls, then a final answer.
/// Each entry is `(tool, arguments)`.
struct ScriptedProvider {
    script: Vec<(&'static str, serde_json::Value)>,
    calls: AtomicUsize,
}

impl ScriptedProvider {
    fn new(script: Vec<(&'static str, serde_json::Value)>) -> Self {
        Self {
            script,
            calls: AtomicUsize::new(0),
        }
    }
}

impl ModelProvider for ScriptedProvider {
    fn id(&self) -> &str {
        "scripted"
    }
    fn model(&self) -> &str {
        "scripted-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<R> {
        let n = self.calls.fetch_add(1, Ordering::Relaxed);
        match self.script.get(n) {
            Some((tool, args)) => Ok(R {
                content: String::new(),
                tool_calls: vec![crate::provider::ModelToolCall {
                    id: format!("c{n}"),
                    name: (*tool).to_string(),
                    arguments: args.clone(),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            }),
            None => Ok(R::text("finished [DONE]")),
        }
    }
}

/// A provider that records the messages of every model request. The
/// approval acceptance needs to prove what the MODEL received, not only what
/// the tool callback saw.
struct ApprovalRecordingProvider {
    calls: AtomicUsize,
    seen: Arc<std::sync::Mutex<Vec<Vec<String>>>>,
    args: serde_json::Value,
}

impl ModelProvider for ApprovalRecordingProvider {
    fn id(&self) -> &str {
        "recording"
    }
    fn model(&self) -> &str {
        "recording-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<R> {
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(req.messages.iter().map(|m| m.content.clone()).collect());
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Ok(R {
                content: String::new(),
                tool_calls: vec![crate::provider::ModelToolCall {
                    id: "c0".into(),
                    name: "delete_file".into(),
                    arguments: self.args.clone(),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            })
        } else {
            Ok(R::text("finished [DONE]"))
        }
    }
}

/// A provider that answers every request with the same judge JSON, and
/// counts how many times it was asked (the judge shares the transport).
struct JudgeProvider {
    answer: String,
    calls: Arc<AtomicUsize>,
}

impl ModelProvider for JudgeProvider {
    fn id(&self) -> &str {
        "judge"
    }
    fn model(&self) -> &str {
        "judge-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<R> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(R::text(&self.answer))
    }
}

fn gate_tools() -> Arc<RwLock<ToolRegistry>> {
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let reg = tools.write();
    reg.register(FnTool::new(
        ToolSpec {
            name: "delete_file".into(),
            description: "delete".into(),
            parameters: serde_json::json!({}),
        },
        |_| Ok("deleted".to_string()),
    ));
    reg.register(FnTool::new(
        ToolSpec {
            name: "run_shell".into(),
            description: "shell".into(),
            parameters: serde_json::json!({}),
        },
        |_| Ok("ran".to_string()),
    ));
    drop(reg);
    tools
}

fn temp_file(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "close_gate_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("victim.txt");
    std::fs::write(&f, b"0123456789").unwrap();
    f
}

fn agent_with(provider: impl ModelProvider + 'static, config: AgentConfig) -> Agent {
    let providers = Arc::new(ProviderRegistry::new());
    let pid = provider.id().to_string();
    providers.register(provider);
    let mut config = config;
    config.provider_id = pid;
    Agent::new(providers, gate_tools(), config)
}

fn counting_router(
    decision: crate::approval::Decision,
    calls: Arc<AtomicUsize>,
    seen: Arc<std::sync::Mutex<Vec<crate::approval::ApprovalView>>>,
) -> crate::approval::ApprovalRouter {
    Arc::new(move |v: &crate::approval::ApprovalView| {
        calls.fetch_add(1, Ordering::SeqCst);
        seen.lock().unwrap().push(v.clone());
        let _ = crate::approval::resolve(&v.approval_id, decision);
    })
}
mod loop_cases;
mod media_cases;
mod policy_cases;
mod prompt_cases;
mod v531_history_tests;
