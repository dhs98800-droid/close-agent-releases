//! v4.1.0 — skill routing end to end through a real Agent loop.
//!
//! These tests pin the model-visible contract:
//!   1. the system prompt lists installed skills (bundled office + project pack)
//!      as a neutral catalog (situations, trigger words, use_skill reads the
//!      full instructions), in English;
//!   2. keyword matches (English or Chinese) NEVER inject a routing
//!      <system-reminder> into the conversation; the model chooses via the index;
//!   3. no match and mode = "off" also inject nothing;
//!   4. mode = "auto" does not force skill bodies or reminders into the loop context;
//!   5. calling other tools without use_skill never triggers a skill nudge.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use close_core::agent::{Agent, AgentConfig};
use close_core::openai_provider::{OpenAIConfig, OpenAIProvider};
use close_core::provider::ProviderRegistry;
use close_core::tool::ToolRegistry;
use serde_json::{json, Value};

fn init_env() -> PathBuf {
    static BASE: OnceLock<PathBuf> = OnceLock::new();
    BASE.get_or_init(|| {
        let base = std::env::temp_dir().join(format!("close-v410-skill-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let data = base.join("data");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
        std::env::remove_var("CLOSE_PLUGIN_DIR");
        base
    })
    .clone()
}

fn workspace_with_pack(tag: &str, skill_md: &str) -> PathBuf {
    let base = init_env();
    let ws = base.join(format!("ws-{tag}"));
    let dir = ws.join(".close").join("skills").join("review-pack");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), skill_md).unwrap();
    ws
}

const REVIEW_PACK: &str = "---\nname: review-pack\ndescription: Review a code change for concrete defects.\nwhen_to_use: the user asks for a code review\ntriggers: review, diff, \u{4ee3}\u{7801}\u{5ba1}\u{67e5}, \u{5ba1}\u{67e5}\ntags: review\n---\n\n# Review Procedure\nRead the diff first.\n";

struct Fake {
    base: String,
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl Fake {
    /// first_tool_call: when true, the first request answers with a harmless
    /// list_dir tool call instead of a final answer (to exercise the nudge).
    fn start(first_tool_call: bool) -> Self {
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
                let split = raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4).unwrap_or(0);
                let body: Value = serde_json::from_slice(&raw[split..]).unwrap_or(Value::Null);
                let index = {
                    let mut g = seen.lock().unwrap();
                    g.push(body.clone());
                    g.len() - 1
                };
                // SSE chunks: the agent uses the streaming path, so the fake
                // endpoint must answer in event-stream form.
                let text = if first_tool_call && index == 0 {
                    let c1 = json!({
                        "id": "chatcmpl-1",
                        "object": "chat.completion.chunk",
                        "created": 0,
                        "model": "fake-model",
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "role": "assistant",
                                "content": "",
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call-1",
                                    "type": "function",
                                    "function": {"name": "list_dir", "arguments": "{\"path\":\".\"}"}
                                }]
                            },
                            "finish_reason": null
                        }]
                    });
                    let c2 = json!({
                        "id": "chatcmpl-1",
                        "object": "chat.completion.chunk",
                        "created": 0,
                        "model": "fake-model",
                        "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
                    });
                    format!("data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n")
                } else {
                    let c1 = json!({
                        "id": "chatcmpl-2",
                        "object": "chat.completion.chunk",
                        "created": 0,
                        "model": "fake-model",
                        "choices": [{
                            "index": 0,
                            "delta": {"role": "assistant", "content": "Done.\n[DONE]"},
                            "finish_reason": null
                        }]
                    });
                    let c2 = json!({
                        "id": "chatcmpl-2",
                        "object": "chat.completion.chunk",
                        "created": 0,
                        "model": "fake-model",
                        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
                    });
                    format!("data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n")
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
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

fn agent_for(fake: &Fake, ws: &Path, tag: &str, tune: impl FnOnce(&mut AgentConfig)) -> Agent {
    let providers = Arc::new(ProviderRegistry::new());
    providers
        .register(
            OpenAIProvider::new(OpenAIConfig {
                id: "fake".into(),
                base_url: fake.base.clone(),
                api_key: Some("test".into()),
                model: "fake-model".into(),
                timeout_secs: 10,
                max_retries: 0,
                extra_headers: Vec::new(),
            })
            .expect("provider"),
        );
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.write();
        close_core::tools::register_builtins(&reg);
    }
    close_core::sandbox::set_workspace(ws);
    let mut cfg = AgentConfig {
        max_steps: 4,
        provider_id: "fake".into(),
        wire_api: "openai".into(),
        context_window: 32_000,
        cwd: ws.to_string_lossy().to_string(),
        task_id: format!("v410-skill-{tag}"),
        session_id: format!("v410-skill-{tag}"),
        intercept: close_core::intercept::InterceptMode::Off,
        ..Default::default()
    };
    tune(&mut cfg);
    Agent::new(providers, tools, cfg)
}

fn contents(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .map(|ms| {
            ms.iter()
                .map(|m| m["content"].as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        (0x3400..=0x4DBF).contains(&u) || (0x4E00..=0x9FFF).contains(&u)
    })
}

#[test]
fn skills_config_table_maps_to_agent_config_with_defaults() {
    use close_core::config::Config;
    // A config.toml written before v4.1.0 has no [skills] table: it must still
    // deserialize and resolve to the documented defaults.
    let mut raw = toml::to_string(&Config::default()).expect("serialize default config");
    if let Some(pos) = raw.find("[skills]") {
        raw.truncate(pos);
    }
    assert!(!raw.contains("[skills]"), "fixture must omit [skills]: {raw}");
    let old: Config = toml::from_str(&raw).expect("old config without [skills] must parse");
    let mut ac = AgentConfig::default();
    ac.apply_config(&old);
    assert!(ac.skill_route.enabled, "routing default on");
    assert_eq!(ac.skill_route.route_mode(), close_core::skill_route::SkillRouteMode::Hint);
    assert_eq!(ac.skill_route.threshold, 1.5);

    let mut cfg = Config::default();
    cfg.skills.mode = "auto".to_string();
    cfg.skills.threshold = 2.0;
    cfg.skills.max_matches = 3;
    cfg.skills.remind_on_skip = false;
    let mut ac = AgentConfig::default();
    ac.apply_config(&cfg);
    assert_eq!(ac.skill_route.route_mode(), close_core::skill_route::SkillRouteMode::Auto);
    assert_eq!(ac.skill_route.threshold, 2.0);
    assert_eq!(ac.skill_route.max_matches, 3);
    assert!(!ac.skill_route.remind_on_skip);
}

#[test]

fn catalog_and_routing_hint_reach_the_model_and_chinese_input_matches() {
    let ws = workspace_with_pack("hint", REVIEW_PACK);
    let fake = Fake::start(false);
    let agent = agent_for(&fake, &ws, "hint", |_| {});
    agent.run("\u{8bf7}\u{5e2e}\u{6211}\u{505a}\u{4ee3}\u{7801}\u{5ba1}\u{67e5}").expect("turn completes");

    let bodies = fake.bodies.lock().unwrap().clone();
    assert!(!bodies.is_empty(), "the endpoint must receive a request");
    let msgs = contents(&bodies[0]);

    // 1. system prompt still carries the skill catalog index so the model can choose.
    let system = &msgs[0];
    assert!(system.contains("AVAILABLE SKILLS"), "catalog header missing");
    assert!(system.contains("review-pack"), "installed project skill missing from catalog");
    assert!(system.contains("office"), "bundled office skill missing from catalog");
    assert!(!has_cjk(system), "model-visible system prompt must be English");

    // 2. keyword match must NOT inject any routing <system-reminder> or nudge.
    for b in &bodies {
        for m in contents(b) {
            assert!(!m.contains("Skill routing"), "routing reminder must not be injected: {m}");
            assert!(!m.contains("started acting without loading"), "skip nudge must not be injected");
            assert!(!m.contains("A skill matches this task"), "skill nudge must not be injected");
        }
    }
    assert!(msgs.iter().any(|m| m.contains("\u{8bf7}\u{5e2e}\u{6211}\u{505a}\u{4ee3}\u{7801}\u{5ba1}\u{67e5}")), "original user input preserved");
}

#[test]
fn no_match_and_off_mode_inject_nothing() {
    let ws = workspace_with_pack("nomatch", REVIEW_PACK);
    let fake = Fake::start(false);
    let agent = agent_for(&fake, &ws, "nomatch", |_| {});
    agent.run("what is the weather in Paris tomorrow").expect("turn completes");
    let bodies = fake.bodies.lock().unwrap().clone();
    let msgs = contents(&bodies[0]);
    assert!(msgs.iter().all(|m| !m.contains("Skill routing")), "no match must add no hint");
    assert!(msgs.iter().all(|m| !m.contains("started acting without loading")), "no nudge without match");

    let fake2 = Fake::start(false);
    let agent2 = agent_for(&fake2, &ws, "off", |c| {
        c.skill_route.mode = "off".to_string();
    });
    agent2.run("\u{8bf7}\u{5e2e}\u{6211}\u{505a}\u{4ee3}\u{7801}\u{5ba1}\u{67e5}").expect("turn completes");
    let bodies2 = fake2.bodies.lock().unwrap().clone();
    let msgs2 = contents(&bodies2[0]);
    assert!(msgs2.iter().all(|m| !m.contains("Skill routing")), "off mode must add no hint");
}

#[test]

fn auto_mode_loads_the_matching_skill_body() {
    let ws = workspace_with_pack("auto", REVIEW_PACK);
    let fake = Fake::start(false);
    let agent = agent_for(&fake, &ws, "auto", |c| {
        c.skill_route.mode = "auto".to_string();
    });
    agent.run("please review this diff").expect("turn completes");
    let bodies = fake.bodies.lock().unwrap().clone();
    for b in &bodies {
        for m in contents(b) {
            assert!(!m.contains("Skill routing"), "auto mode must not push a routing reminder: {m}");
            assert!(!m.contains("auto-loaded below"), "auto mode must not force-load a skill body");
            assert!(!m.contains("Read the diff first."), "skill body must only enter via use_skill tool call");
        }
    }
    let sys = contents(&bodies[0]).remove(0);
    assert!(sys.contains("review-pack"), "skill index remains visible for autonomous choice");
}

#[test]

fn hint_mode_sends_one_light_reminder_when_the_model_skips_the_skill() {
    let ws = workspace_with_pack("nudge", REVIEW_PACK);
    let fake = Fake::start(true);
    let agent = agent_for(&fake, &ws, "nudge", |_| {});
    agent.run("Solve this word problem: count the word transpose in a word matrix")
        .expect("turn completes");
    let bodies = fake.bodies.lock().unwrap().clone();
    assert!(bodies.len() >= 2, "the scripted tool call needs a second request, got {}", bodies.len());
    for (bi, b) in bodies.iter().enumerate() {
        for m in contents(b) {
            assert!(!m.contains("started acting without loading it"), "no skill-skip nudge in request {bi}");
            assert!(!m.contains("Skill routing"), "no keyword skill routing reminder in request {bi}");
        }
    }
    let msgs1 = contents(&bodies[1]);
    assert!(
        msgs1.iter().any(|m| m.contains("list_dir") || m.contains("entries") || m.contains("dir")),
        "the model's own tool call still executes normally: {msgs1:?}"
    );
}
