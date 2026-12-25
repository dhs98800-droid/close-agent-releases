//! v4.0.2 — multimodal video/audio contract tests.
//!
//! Covers the public behaviour added in 4.0.2:
//! * per-model video/audio declarations persist in config and resolve through
//!   the same OR rule as vision;
//! * read_media is registered and English, but injected on the wire only when
//!   the model declares video/audio support;
//! * unsupported calls answer with a clear English message listing the
//!   unsupported modalities;
//! * audio attaches as audio content, video frames attach as images, and a
//!   missing ffmpeg/ffprobe degrades explicitly (or falls back to raw inline
//!   video on the Gemini wire).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use close_core::agent::{Agent, AgentConfig};
use close_core::config::{Config, ModelConfig, ModelProfile};
use close_core::media::MediaRuntime;
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
};
use close_core::tool::{Tool, ToolArgs, ToolOutput, ToolRegistry, ToolSpec};
use close_core::tools::read_media::ReadMediaTool;
use close_core::tools::register_builtins;
use parking_lot::RwLock;

fn wav_bytes() -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&36u32.to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&[1, 0, 1, 0, 0x80, 0x3e, 0, 0, 0, 0x7d, 0, 0, 2, 0, 16, 0]);
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes
}

fn mp4_bytes() -> Vec<u8> {
    let mut bytes = vec![0u8; 24];
    bytes[4..8].copy_from_slice(b"ftyp");
    bytes[8..12].copy_from_slice(b"isom");
    bytes
}

fn temp_file(tag: &str, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("close_v402_contract_{tag}_{}_{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

struct ScriptedProvider {
    calls: AtomicUsize,
    tool_name: String,
    args: serde_json::Value,
    wire: &'static str,
    last: Arc<Mutex<Option<ChatRequest>>>,
}

impl ModelProvider for ScriptedProvider {
    fn id(&self) -> &str {
        "scripted"
    }
    fn model(&self) -> &str {
        "scripted-model"
    }
    fn wire_name(&self) -> &'static str {
        self.wire
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        *self.last.lock().unwrap() = Some(req);
        if self.calls.fetch_add(1, Ordering::Relaxed) == 0 {
            Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ModelToolCall {
                    id: "call-1".into(),
                    name: self.tool_name.clone(),
                    arguments: self.args.clone(),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            })
        } else {
            Ok(ChatResponse::text("ok\n[DONE]"))
        }
    }
}

struct StubReadMediaTool {
    output: String,
}

impl Tool for StubReadMediaTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_media".into(),
            description: "Read a local video or audio file as multimodal content you can inspect.".into(),
            parameters: close_core::tool::object_schema(
                vec!["path"],
                serde_json::json!({"path": {"type": "string"}}),
            ),
        }
    }
    fn run(&self, _args: ToolArgs) -> anyhow::Result<ToolOutput> {
        Ok(self.output.clone())
    }
    fn read_only(&self) -> bool {
        true
    }
}

fn run_scripted(
    tool_call_args: serde_json::Value,
    config: AgentConfig,
    wire: &'static str,
) -> (Vec<ChatMessage>, Vec<close_core::provider::VisionContent>) {
    let providers = Arc::new(ProviderRegistry::new());
    let last = Arc::new(Mutex::new(None));
    providers.register(ScriptedProvider {
        calls: AtomicUsize::new(0),
        tool_name: "read_media".into(),
        args: tool_call_args,
        wire,
        last: last.clone(),
    });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.read().register(ReadMediaTool);
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            max_steps: 5,
            provider_id: "scripted".into(),
            ..config
        },
    );
    let _ = agent.run("inspect the media");
    let req = last.lock().unwrap().clone().expect("provider saw a request");
    (req.messages, req.vision)
}

fn tool_message(messages: &[ChatMessage]) -> String {
    messages
        .iter()
        .rev()
        .find(|m| m.role == close_core::provider::Role::Tool && m.name.as_deref() == Some("read_media"))
        .map(|m| m.content.clone())
        .unwrap_or_default()
}

#[test]
fn config_persists_video_audio_and_defaults_false() {
    // A legacy [model] section without the new fields loads with both disabled.
    let legacy_m: ModelConfig = toml::from_str(
        "provider = \"x\"\nmodel_name = \"m\"\n",
    )
    .expect("legacy model toml");
    assert!(!legacy_m.vision_enabled);
    assert!(!legacy_m.video_enabled);
    assert!(!legacy_m.audio_enabled);
    // A legacy profile without video/audio also loads with both disabled.
    let legacy_p: ModelProfile = toml::from_str("name = \"p\"\n").expect("legacy profile toml");
    assert!(!legacy_p.vision && !legacy_p.video && !legacy_p.audio);

    let mut cfg = Config::default();
    let m = ModelConfig {
        provider: "x".into(),
        model_name: "m".into(),
        vision_enabled: true,
        video_enabled: true,
        audio_enabled: true,
        ..Default::default()
    };
    cfg.model = Some(m);
    cfg.profiles.push(ModelProfile {
        name: "p".into(),
        model: "m".into(),
        vision: true,
        video: true,
        audio: true,
        ..Default::default()
    });
    let raw = toml::to_string_pretty(&cfg).expect("serialize config");
    let back: Config = toml::from_str(&raw).expect("parse config");
    let bm = back.model.as_ref().expect("model");
    assert!(bm.vision_enabled && bm.video_enabled && bm.audio_enabled);
    assert_eq!(back.profiles.len(), 1);
    assert!(back.profiles[0].vision && back.profiles[0].video && back.profiles[0].audio);

    // Effective capabilities use the active profile OR [model] toggles.
    let mut cfg2 = Config::default();
    cfg2.model = Some(ModelConfig {
        provider: "x".into(),
        model_name: "m".into(),
        active_profile: Some("p".into()),
        video_enabled: false,
        audio_enabled: true,
        ..Default::default()
    });
    cfg2.profiles.push(ModelProfile {
        name: "p".into(),
        video: true,
        audio: false,
        ..Default::default()
    });
    let caps = cfg2.effective_media_capabilities();
    assert!(!caps.vision);
    assert!(caps.video, "profile video must be effective");
    assert!(caps.audio, "model audio must be effective");
}

#[test]
fn media_tool_is_english_and_withheld_from_the_static_surface() {
    let reg = ToolRegistry::new();
    register_builtins(&reg);
    assert!(reg.has("read_media"), "read_media must be registered");
    assert!(reg.spec("read_media").is_some());
    assert!(
        !reg.specs().iter().any(|s| s.name == "read_media"),
        "read_media is capability-gated and must not ride the static surface"
    );
    let spec = reg.spec("read_media").unwrap();
    assert!(!spec.description.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)));
    let first = close_core::tool_docs::first_sentence(&spec.description);
    assert!(first.chars().count() <= 96, "{first}");
    assert!(first.ends_with('.'), "{first}");
    let res = reg
        .execute("read_media", serde_json::json!({}), "c-empty")
        .expect("execute returns a result");
    assert!(!res.success);
    assert!(res.output.contains("path"), "{}", res.output);
}

#[test]
fn read_media_reads_local_audio_without_any_front_window() {
    let wav = temp_file("wav", "tone.wav", &wav_bytes());
    let out = ReadMediaTool
        .run_with_runtime(
            serde_json::json!({"path": wav.to_string_lossy()}),
            &MediaRuntime::none(),
        )
        .expect("reads wav");
    assert!(out.contains("media_kind: audio"), "{out}");
    assert!(out.contains("media_mime: audio/wav"), "{out}");
    assert!(out.contains("audio_format: wav"), "{out}");
    let _ = std::fs::remove_dir_all(wav.parent().unwrap());
}

#[test]
fn agent_injects_read_media_only_when_video_or_audio_is_declared() {
    let provider = Arc::new(ProviderRegistry::new());
    provider.register(ScriptedProvider {
        calls: AtomicUsize::new(0),
        tool_name: "read_media".into(),
        args: serde_json::json!({"path": "/tmp/none.wav"}),
        wire: "openai",
        last: Arc::new(Mutex::new(None)),
    });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    register_builtins(&tools.read());
    let base = AgentConfig {
        max_steps: 2,
        provider_id: "scripted".into(),
        ..Default::default()
    };
    let names = |cfg: AgentConfig| {
        let agent = Agent::new(provider.clone(), tools.clone(), cfg);
        agent.wire_spec_names_for_tests()
    };
    assert!(!names(base.clone()).iter().any(|n| n == "read_media"));
    assert!(names(AgentConfig { video_enabled: true, ..base.clone() })
        .iter()
        .any(|n| n == "read_media"));
    assert!(names(AgentConfig { audio_enabled: true, ..base.clone() })
        .iter()
        .any(|n| n == "read_media"));
}

#[test]
fn unsupported_audio_call_lists_unsupported_modalities_in_english() {
    let wav = temp_file("wav_unsupported", "tone.wav", &wav_bytes());
    let (messages, vision) = run_scripted(
        serde_json::json!({"path": wav.to_string_lossy()}),
        AgentConfig::default(),
        "openai",
    );
    let msg = tool_message(&messages);
    assert!(msg.contains("does not declare audio support"), "{msg}");
    assert!(msg.contains("Unsupported modalities for the current model: video, audio"), "{msg}");
    assert!(msg.contains("Supported modalities for the current model: none"), "{msg}");
    assert!(!msg.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "model text must be English: {msg}");
    assert!(vision.is_empty(), "disabled capability must not attach media: {vision:?}");
    let _ = std::fs::remove_dir_all(wav.parent().unwrap());
}

#[test]
fn enabled_audio_attaches_as_audio_content_on_openai_wire() {
    let wav = temp_file("wav_enabled", "tone.wav", &wav_bytes());
    let (messages, vision) = run_scripted(
        serde_json::json!({"path": wav.to_string_lossy()}),
        AgentConfig { audio_enabled: true, ..Default::default() },
        "openai",
    );
    assert_eq!(vision.len(), 1, "audio must be attached once: {vision:?}");
    assert_eq!(vision[0].mime, "audio/wav");
    assert!(!vision[0].base64.is_empty());
    let msg = tool_message(&messages);
    assert!(msg.contains("attached to this message as multimodal content"), "{msg}");
    assert!(msg.contains("input_audio"), "{msg}");
    let _ = std::fs::remove_dir_all(wav.parent().unwrap());
}

#[test]
fn enabled_video_without_ffmpeg_reports_clear_degradation_on_openai_wire() {
    let mp4 = temp_file("mp4_unavailable", "clip.mp4", &mp4_bytes());
    let output = format!(
        "media_kind: video\nmedia_path: {}\nmedia_mime: video/mp4\nmedia_format: mp4\nbytes: 24\nduration_sec: unknown\nframe_extraction: unavailable\nmissing_runtime: ffmpeg\nruntime_hint: ffmpeg and ffprobe were not found on PATH.\n",
        mp4.display()
    );
    let stub = StubReadMediaTool { output };
    let providers = Arc::new(ProviderRegistry::new());
    let last = Arc::new(Mutex::new(None));
    providers.register(ScriptedProvider {
        calls: AtomicUsize::new(0),
        tool_name: "read_media".into(),
        args: serde_json::json!({"path": mp4.to_string_lossy()}),
        wire: "openai",
        last: last.clone(),
    });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.read().register(StubReadMediaTool { output: stub.output.clone() });
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            max_steps: 5,
            provider_id: "scripted".into(),
            video_enabled: true,
            ..Default::default()
        },
    );
    let _ = agent.run("watch the clip");
    let req = last.lock().unwrap().clone().expect("request");
    let msg = tool_message(&req.messages);
    assert!(msg.contains("ffmpeg and ffprobe were not found on PATH"), "{msg}");
    assert!(msg.contains("NOT attached"), "{msg}");
    assert!(msg.contains("Gemini wire"), "{msg}");
    assert!(req.vision.is_empty(), "openai wire must not attach raw video: {:?}", req.vision);
    let _ = std::fs::remove_dir_all(mp4.parent().unwrap());
}

#[test]
fn enabled_video_frames_attach_as_images_when_extracted() {
    let png: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D', b'R',
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15,
        0xc4, 0x89,
    ];
    let frame = temp_file("frame", "frame_01.png", png);
    let output = format!(
        "media_kind: video\nmedia_path: /tmp/clip.mp4\nmedia_mime: video/mp4\nmedia_format: mp4\nbytes: 24\nduration_sec: 1.000\nframe_extraction: ok\nframe_path: {}\nframe_index: 1\n",
        frame.display()
    );
    let providers = Arc::new(ProviderRegistry::new());
    let last = Arc::new(Mutex::new(None));
    providers.register(ScriptedProvider {
        calls: AtomicUsize::new(0),
        tool_name: "read_media".into(),
        args: serde_json::json!({"path": "/tmp/clip.mp4"}),
        wire: "openai",
        last: last.clone(),
    });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.read().register(StubReadMediaTool { output });
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            max_steps: 5,
            provider_id: "scripted".into(),
            video_enabled: true,
            ..Default::default()
        },
    );
    let _ = agent.run("watch the clip");
    let req = last.lock().unwrap().clone().expect("request");
    assert_eq!(req.vision.len(), 1, "frame must be attached as image content: {:?}", req.vision);
    assert_eq!(req.vision[0].mime, "image/png");
    let msg = tool_message(&req.messages);
    assert!(msg.contains("1 frame(s) from the video"), "{msg}");
    assert!(msg.contains("attached to this message as image content"), "{msg}");
    let _ = std::fs::remove_dir_all(frame.parent().unwrap());
}

#[test]
fn gemini_wire_falls_back_to_raw_video_inline_when_frames_unavailable() {
    let mp4 = temp_file("mp4_gemini", "clip.mp4", &mp4_bytes());
    let output = format!(
        "media_kind: video\nmedia_path: {}\nmedia_mime: video/mp4\nmedia_format: mp4\nbytes: 24\nduration_sec: unknown\nframe_extraction: unavailable\nmissing_runtime: ffmpeg\n",
        mp4.display()
    );
    let providers = Arc::new(ProviderRegistry::new());
    let last = Arc::new(Mutex::new(None));
    providers.register(ScriptedProvider {
        calls: AtomicUsize::new(0),
        tool_name: "read_media".into(),
        args: serde_json::json!({"path": mp4.to_string_lossy()}),
        wire: "gemini",
        last: last.clone(),
    });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.read().register(StubReadMediaTool { output });
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            max_steps: 5,
            provider_id: "scripted".into(),
            video_enabled: true,
            ..Default::default()
        },
    );
    let _ = agent.run("watch the clip");
    let req = last.lock().unwrap().clone().expect("request");
    assert_eq!(req.vision.len(), 1, "{:?}", req.vision);
    assert_eq!(req.vision[0].mime, "video/mp4");
    let msg = tool_message(&req.messages);
    assert!(msg.contains("inlineData on the Gemini wire"), "{msg}");
    let _ = std::fs::remove_dir_all(mp4.parent().unwrap());
}

#[test]
fn anthropic_wire_reports_audio_as_unattachable_in_english() {
    let wav = temp_file("wav_anthropic", "tone.wav", &wav_bytes());
    let (messages, vision) = run_scripted(
        serde_json::json!({"path": wav.to_string_lossy()}),
        AgentConfig { audio_enabled: true, ..Default::default() },
        "anthropic",
    );
    let msg = tool_message(&messages);
    assert!(msg.contains("Anthropic Messages wire has no audio content part"), "{msg}");
    assert!(msg.contains("NOT attached"), "{msg}");
    assert!(vision.is_empty(), "anthropic wire cannot carry audio: {vision:?}");
    let _ = std::fs::remove_dir_all(wav.parent().unwrap());
}

#[test]
fn unsupported_video_message_lists_only_video_when_audio_is_enabled() {
    let mp4 = temp_file("mp4_unsupported", "clip.mp4", &mp4_bytes());
    let (messages, vision) = run_scripted(
        serde_json::json!({"path": mp4.to_string_lossy()}),
        AgentConfig { audio_enabled: true, ..Default::default() },
        "openai",
    );
    let msg = tool_message(&messages);
    assert!(msg.contains("Unsupported modalities for the current model: video."), "{msg}");
    assert!(msg.contains("Supported modalities for the current model: audio."), "{msg}");
    assert!(vision.is_empty());
    let _ = std::fs::remove_dir_all(mp4.parent().unwrap());
}
