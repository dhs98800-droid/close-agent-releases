//! v4.5.0 regressions: truthful image bridge + actionable wrong-tool guidance.

use std::sync::{Arc, Mutex};
use close_core::agent::{Agent, AgentConfig};
use close_core::provider::{ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry};
use close_core::tool::ToolRegistry;
use parking_lot::RwLock;
use serde_json::json;

const PNG_1X1: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D', b'R',
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89,
];

struct Scripted {
    calls: Arc<Mutex<Vec<ChatRequest>>>,
    batches: Mutex<std::collections::VecDeque<Vec<ModelToolCall>>>,
}

impl ModelProvider for Scripted {
    fn id(&self) -> &str { "scripted" }
    fn model(&self) -> &str { "scripted-model" }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.calls.lock().unwrap().push(req);
        let next = self.batches.lock().unwrap().pop_front();
        match next {
            Some(calls) if !calls.is_empty() => Ok(ChatResponse {
                content: String::new(),
                tool_calls: calls,
                usage: None,
                stop_reason: None,
            }),
            _ => Ok(ChatResponse::text("finished\n[DONE]")),
        }
    }
}

fn call(id: &str, path: &std::path::Path, extra: serde_json::Value) -> ModelToolCall {
    let mut args = json!({"path": path.to_string_lossy()});
    if let (Some(a), Some(b)) = (args.as_object_mut(), extra.as_object()) {
        for (k, v) in b { a.insert(k.clone(), v.clone()); }
    }
    ModelToolCall { id: id.to_string(), name: "read_file".into(), arguments: args, signature: None }
}

fn run_scenario(
    dir: &std::path::Path,
    batches: Vec<Vec<ModelToolCall>>,
    vision_enabled: bool,
) -> (Vec<ChatRequest>, close_core::agent::AgentOutcome) {
    let providers = Arc::new(ProviderRegistry::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    providers.register(Scripted {
        calls: calls.clone(),
        batches: Mutex::new(batches.into_iter().collect()),
    });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.read().register(close_core::tools::read_file::ReadFileTool);
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            max_steps: 8,
            provider_id: "scripted".into(),
            task_id: format!("v450-{}", uuid::Uuid::new_v4()),
            vision_enabled,
            ..Default::default()
        },
    );
    let outcome = agent.run("inspect the images").expect("agent run");
    let captured = calls.lock().unwrap().clone();
    (captured, outcome)
}

fn tool_message(req: &ChatRequest, name: &str, id: Option<&str>) -> String {
    req.messages
        .iter()
        .find(|m| {
            m.role == close_core::provider::Role::Tool
                && m.name.as_deref() == Some(name)
                && id.map(|want| m.tool_call_id.as_deref() == Some(want)).unwrap_or(true)
        })
        .map(|m| m.content.clone())
        .unwrap_or_default()
}

fn write_png(path: &std::path::Path) {
    std::fs::write(path, PNG_1X1).expect("write png");
}

#[test]
fn attached_image_reaches_request_and_tool_message_is_truthful_with_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("shot.png");
    write_png(&p);
    let (calls, _outcome) = run_scenario(
        dir.path(),
        vec![vec![call("c1", &p, json!({}))]],
        true,
    );
    assert!(calls.len() >= 2, "expected a follow-up request after the tool result");
    let req = &calls[1];
    assert_eq!(req.vision.len(), 1, "the next request must carry the image");
    assert_eq!(req.vision[0].mime, "image/png");
    assert!(!req.vision[0].base64.is_empty(), "image bytes missing");
    assert!(!req.vision[0].offloaded, "a fresh attachment must not be offloaded");

    let msg = tool_message(req, "read_file", Some("c1"));
    assert!(msg.contains("[image attached]"), "{msg}");
    assert!(msg.contains("attachment #1"), "{msg}");
    assert!(msg.contains("file: shot.png"), "must name the file: {msg}");
    assert!(msg.contains("path: "), "must carry the path: {msg}");
    assert!(msg.contains("mime: image/png"), "must carry the mime: {msg}");
    assert!(msg.contains("dimensions: 1x1"), "must carry dimensions: {msg}");
    assert!(msg.contains("size: 33 bytes"), "must carry the byte size: {msg}");
    assert!(!msg.contains("binary file not supported"), "old misleading error: {msg}");
    assert!(!msg.contains("you can SEE it directly"), "old boilerplate: {msg}");
}

#[test]
fn vision_disabled_reports_not_attached_and_sends_no_image() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("shot.png");
    write_png(&p);
    let (calls, _outcome) = run_scenario(
        dir.path(),
        vec![vec![call("c1", &p, json!({}))]],
        false,
    );
    let req = &calls[1];
    assert!(req.vision.is_empty(), "vision disabled must not attach bytes");
    let msg = tool_message(req, "read_file", Some("c1"));
    assert!(msg.contains("[image NOT attached]"), "{msg}");
    assert!(msg.contains("vision is disabled"), "{msg}");
    assert!(msg.contains("cannot see"), "{msg}");
    assert!(msg.contains("file: shot.png"), "metadata still present: {msg}");
    assert!(msg.contains("dimensions: 1x1"), "{msg}");
    assert!(!msg.contains("are included in this request as multimodal image content"), "{msg}");
    assert!(msg.contains("run_shell"), "must name a visible fallback: {msg}");
}

#[test]
fn batch_read_file_attaches_every_image_up_to_the_cap_truthfully() {
    let dir = tempfile::tempdir().unwrap();
    let mut calls_out = Vec::new();
    for i in 0..3 {
        let p = dir.path().join(format!("fig{i}.png"));
        write_png(&p);
        calls_out.push(call(&format!("b{i}"), &p, json!({})));
    }
    let (calls, _outcome) = run_scenario(dir.path(), vec![calls_out], true);
    let req = &calls[1];
    assert_eq!(req.vision.len(), 3, "all three batch images must attach");
    for i in 0..3 {
        let msg = tool_message(req, "read_file", Some(&format!("b{i}")));
        assert!(msg.contains("[image attached]"), "i={i}: {msg}");
        assert!(msg.contains(&format!("file: fig{i}.png")), "i={i}: {msg}");
        assert!(msg.contains("attachment #"), "i={i}: {msg}");
    }
    // Over the per-turn cap: the extra images are reported NOT attached, not claimed.
    let mut many = Vec::new();
    for i in 0..17 {
        let p = dir.path().join(format!("many{i}.png"));
        write_png(&p);
        many.push(call(&format!("m{i}"), &p, json!({})));
    }
    let (calls, _outcome) = run_scenario(dir.path(), vec![many], true);
    let req = &calls[1];
    assert_eq!(req.vision.len(), 16, "per-turn cap is 16");
    let not_attached = (0..17)
        .map(|i| tool_message(req, "read_file", Some(&format!("m{i}"))))
        .filter(|m| m.contains("[image NOT attached]"))
        .count();
    assert_eq!(not_attached, 1, "exactly one image over the cap must be reported NOT attached");
}

#[test]
fn binary_true_returns_base64_and_skips_attachment() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("raw.png");
    write_png(&p);
    let (calls, _outcome) = run_scenario(
        dir.path(),
        vec![vec![call("c1", &p, json!({"binary": true}))]],
        true,
    );
    let req = &calls[1];
    assert!(req.vision.is_empty(), "explicit binary=true must not be hijacked into an attachment");
    let msg = tool_message(req, "read_file", Some("c1"));
    assert!(msg.contains("base64:"), "{msg}");
    assert!(!msg.contains("[image attached]"), "{msg}");
}

fn registry() -> ToolRegistry {
    let reg = ToolRegistry::new();
    close_core::tools::register_builtins(&reg);
    reg
}

#[test]
fn wrong_tool_errors_point_to_visible_alternatives_in_cli() {
    close_core::tool_surface::set_run_surface(close_core::tool_surface::RunSurface::Cli);
    close_core::tool_surface::set_config_override("auto");
    close_core::tool_guidance::set_media_input_enabled(false);
    let reg = registry();
    let dir = tempfile::tempdir().unwrap();

    // read_file on a directory -> list_dir
    let r = reg.execute("read_file", json!({"path": dir.path().to_string_lossy()}), "g1").unwrap();
    assert!(!r.success, "{}", r.output);
    assert!(r.output.contains("list_dir"), "{}", r.output);
    assert!(r.output.contains("[guidance]"), "{}", r.output);

    // list_dir on a file -> read_file
    let f = dir.path().join("note.txt");
    std::fs::write(&f, "hello").unwrap();
    let r = reg.execute("list_dir", json!({"dir": f.to_string_lossy()}), "g2").unwrap();
    assert!(!r.success, "{}", r.output);
    assert!(r.output.contains("read_file"), "{}", r.output);

    // read_file on an audio file -> visible run_shell (read_media hidden when capability off)
    let mp3 = dir.path().join("sound.mp3");
    std::fs::write(&mp3, [0x49, 0x44, 0x33, 0x04, 0, 0, 0, 0, 0, 0]).unwrap();
    let r = reg.execute("read_file", json!({"path": mp3.to_string_lossy()}), "g3").unwrap();
    assert!(!r.success, "{}", r.output);
    assert!(r.output.contains("run_shell"), "{}", r.output);
    for hidden in ["workspace_read", "screenshot", "show_image", "read_media"] {
        assert!(!r.output.contains(hidden), "CLI guidance must not recommend hidden {hidden}: {}", r.output);
    }

    // read_media on text -> read_file
    let r = reg.execute("read_media", json!({"path": f.to_string_lossy()}), "g4").unwrap();
    assert!(!r.success, "{}", r.output);
    assert!(r.output.contains("read_file"), "{}", r.output);

    // unknown tool -> tool_help
    let err = reg.execute("definitely_not_a_tool", json!({}), "g5").unwrap_err().to_string();
    assert!(err.contains("Tool not found"), "{err}");
    assert!(err.contains("tool_help"), "{err}");

    // GUI-only hidden tool in CLI -> visible alternative, never itself
    let r = reg.execute("workspace_read", json!({}), "g6");
    if let Ok(res) = r {
        if !res.success {
            assert!(res.output.contains("[guidance]"), "{}", res.output);
            assert!(res.output.contains("run_shell") || res.output.contains("tool_help"), "{}", res.output);
        }
    }
    close_core::tool_surface::set_run_surface(close_core::tool_surface::RunSurface::Gui);
}

#[test]
fn every_alternative_target_is_never_hidden_in_cli() {
    close_core::tool_surface::set_run_surface(close_core::tool_surface::RunSurface::Cli);
    close_core::tool_surface::set_config_override("auto");
    for tool in ["read_file", "read_media", "list_dir", "apply_patch", "write_file", "worker", "terminal_send", "job_output", "todo_write", "tool_help"] {
        for alt in close_core::tool_guidance::alternatives_for(tool, &[]) {
            assert!(!close_core::tool_surface::hidden_now(&alt), "{tool} -> hidden {alt}");
        }
    }
    close_core::tool_surface::set_run_surface(close_core::tool_surface::RunSurface::Gui);
}
