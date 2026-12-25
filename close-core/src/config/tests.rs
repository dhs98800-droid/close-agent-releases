/// The CLI and the settings sheet both take these from a string, so the
/// round-trip is the contract: whatever `as_str` prints, `parse` must read
/// back, and a typo must be `None` rather than a silent default.
#[test]
fn reasoning_spellings_round_trip() {
    for m in [ReasoningMode::Off, ReasoningMode::On, ReasoningMode::Auto] {
        assert_eq!(ReasoningMode::parse(m.as_str()), Some(m), "{m:?}");
    }
    for e in ReasoningEffort::all() {
        assert_eq!(ReasoningEffort::parse(e.as_str()), Some(e), "{e:?}");
    }
    assert_eq!(ReasoningMode::parse("maybe"), None);
    assert_eq!(ReasoningEffort::parse("extreme"), None);
    // Case and surrounding space are the user's, not ours.
    assert_eq!(ReasoningMode::parse(" AUTO "), Some(ReasoningMode::Auto));
    assert_eq!(ReasoningEffort::parse("High"), Some(ReasoningEffort::High));
}

use super::*;

#[test]
fn defaults_are_reasonable() {
    let cfg = Config::default();
    assert!(cfg.kernel.max_tasks > 0);
    assert!(cfg.runtime.workers >= 1);
    assert!(!cfg.runtime.cache_dir.as_os_str().is_empty());
}

/// v3.1.1 (G04): a fresh configuration must never start in full autonomy.
/// The defaults are the shared floor for GUI, CLI and TUI; an explicit
/// value written by a user is a different path (tested at the user-config
/// boundary in close-gui).
#[test]
fn default_config_and_first_run_setup_bind_no_vendor() {
    // Model defaults are neutral: no provider id, host or model name.
    let m = ModelConfig::default();
    assert!(
        m.provider.is_empty(),
        "default provider must not name a vendor: {:?}",
        m.provider
    );
    assert!(
        m.base_url.is_empty(),
        "default base_url must not point at a vendor: {:?}",
        m.base_url
    );
    assert!(
        m.model_name.is_empty(),
        "default model must not name a vendor model: {:?}",
        m.model_name
    );
    let cfg = Config::default();
    assert!(cfg.model.is_none());
    for p in &cfg.providers {
        assert!(
            p.base_url.is_empty(),
            "default provider entry has a host: {:?}",
            p.base_url
        );
        assert!(
            p.model.is_empty(),
            "default provider entry has a model: {:?}",
            p.model
        );
    }
    let raw_default = toml::to_string_pretty(&cfg).expect("serialize defaults");
    for forbidden in [
        "deepseek",
        "api.openai.com",
        "gpt-3.5",
        "anthropic.com",
        "generativelanguage",
    ] {
        assert!(
            !raw_default.contains(forbidden),
            "default config serialization mentions {forbidden}:\n{raw_default}"
        );
    }

    // first_run_setup writes the same neutral defaults instead of a
    // DeepSeek-branded starting config.
    let dir = std::env::temp_dir().join(format!("close_first_run_neutral_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let saved = std::env::var_os("CLOSE_CODE_HOME");
    let saved_key = std::env::var_os("CLOSE_CODE_API_KEY");
    let saved_oai = std::env::var_os("CLOSE_OPENAI_API_KEY");
    std::env::set_var("CLOSE_CODE_HOME", &dir);
    std::env::remove_var("CLOSE_CODE_API_KEY");
    std::env::remove_var("CLOSE_OPENAI_API_KEY");
    Config::first_run_setup().expect("first_run_setup");
    let raw = std::fs::read_to_string(dir.join("config.toml")).expect("written config");
    for forbidden in [
        "deepseek",
        "api.deepseek.com",
        "deepseek-v4-flash",
        "api.openai.com",
    ] {
        assert!(
            !raw.contains(forbidden),
            "first-run config still mentions {forbidden}:\n{raw}"
        );
    }
    let parsed = Config::load(&dir.join("config.toml")).expect("first-run config parses");
    let fm = parsed.model.expect("[model] present");
    assert!(fm.provider.is_empty());
    assert!(fm.base_url.is_empty());
    assert!(fm.model_name.is_empty());
    if let Some(v) = saved {
        std::env::set_var("CLOSE_CODE_HOME", v);
    } else {
        std::env::remove_var("CLOSE_CODE_HOME");
    }
    if let Some(v) = saved_key {
        std::env::set_var("CLOSE_CODE_API_KEY", v);
    }
    if let Some(v) = saved_oai {
        std::env::set_var("CLOSE_OPENAI_API_KEY", v);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fresh_defaults_ask_before_acting() {
    let m = ModelConfig::default();
    assert_eq!(
        m.autonomy_level,
        AutonomyLevel::Balanced,
        "default autonomy must not be full"
    );
    assert!(!m.trust_mode, "trust mode must default off");
    let cfg = Config::default();
    assert_eq!(
        cfg.tools.sandbox, "workspace",
        "child processes stay in the workspace sandbox"
    );
    assert!(
        cfg.tools.intercept.trim().is_empty(),
        "approval tier follows the sandbox by default"
    );
    assert_eq!(
        crate::intercept::InterceptMode::from_sandbox(crate::sandbox::SandboxMode::parse(
            &cfg.tools.sandbox
        )),
        crate::intercept::InterceptMode::Smart,
        "workspace sandbox must derive smart approval"
    );
}

#[test]
fn a_cloud_endpoint_without_a_key_is_not_usable() {
    let mut cfg = Config::default();
    let mut m = cfg.model.clone().unwrap_or_default();
    m.base_url = "https://api.deepseek.com/v1".into();
    m.api_key = String::new();
    cfg.model = Some(m);
    assert!(
        !cfg.has_usable_provider(),
        "no-key cloud must be reported as unusable"
    );
    cfg.model.as_mut().unwrap().api_key = "sk-x".into();
    assert!(cfg.has_usable_provider());
    // A local endpoint needs no key.
    let mut local = Config::default();
    let mut lm = local.model.clone().unwrap_or_default();
    lm.base_url = "http://127.0.0.1:11434/v1".into();
    lm.api_key = String::new();
    local.model = Some(lm);
    assert!(local.has_usable_provider());
}

#[test]
fn context_window_resolves_from_profile_then_model_then_default() {
    let mut cfg = Config::default();
    // v1.0.71 doc/behaviour sync: this asserted 8k, which is the value the
    // code stopped using in 1.0.69. An 8k window leaves ~3.9k tokens of
    // usable history, so the conversation was silently discarded long
    // before the window was actually full.
    assert_eq!(
        cfg.context_window(),
        32_768,
        "default for an unknown/empty model is 32k"
    );
    cfg.model = Some(ModelConfig {
        context_window: Some(64_000),
        ..Default::default()
    });
    assert_eq!(
        cfg.context_window(),
        64_000,
        "model value wins when no profile"
    );
    cfg.profiles.push(ModelProfile {
        name: "big".into(),
        vendor: "custom".into(),
        base_url: String::new(),
        api_key: String::new(),
        api_key_ref: None,
        model: String::new(),
        vision: false,
        reasoning: ReasoningMode::Off,
        effort: ReasoningEffort::Max,
        context_window: 1_000_000,
        thinking_wire: String::new(),
        wire_api: String::new(),
        ..Default::default()
    });
    cfg.model.as_mut().unwrap().active_profile = Some("big".into());
    assert_eq!(cfg.context_window(), 1_000_000, "active profile wins");
}

#[test]
fn user_context_window_always_wins_over_known_table() {
    // v1.0.58 (C) bug-fix: the user's explicit value wins EVEN below 32k.
    // (The old expectation `v4-flash is 1M despite stale 8192` was the bug.)
    let mut cfg = Config::default();
    cfg.model = Some(ModelConfig {
        model_name: "deepseek-v4-flash".into(),
        context_window: Some(8192), // explicit user value
        ..Default::default()
    });
    assert_eq!(cfg.context_window(), 8192, "user's 8k must win on v4-flash");
    assert_eq!(
        cfg.context_window_with_source(),
        (8192, ContextWindowSource::User)
    );

    // Unset → auto-detect from the model name (the table is a fallback only).
    let mut cfg2 = Config::default();
    cfg2.model = Some(ModelConfig {
        model_name: "deepseek-v4-flash".into(),
        context_window: None,
        ..Default::default()
    });
    assert_eq!(cfg2.context_window(), 1_000_000, "unset => auto-detect");
    assert_eq!(
        cfg2.context_window_with_source(),
        (1_000_000, ContextWindowSource::Auto)
    );

    // A genuinely large explicit window is respected as user intent.
    let mut cfg3 = Config::default();
    cfg3.model = Some(ModelConfig {
        model_name: "deepseek-v4-flash".into(),
        context_window: Some(64_000),
        ..Default::default()
    });
    assert_eq!(cfg3.context_window(), 64_000);

    // Unknown model, unset → auto default. v1.0.69: 32k, not 8k — the
    // window sizes the usable history budget, so an under-sized default
    // silently throws the conversation away after a turn or two.
    let mut cfg4 = Config::default();
    cfg4.model = Some(ModelConfig {
        model_name: "my-custom-model".into(),
        context_window: None,
        ..Default::default()
    });
    assert_eq!(cfg4.context_window(), 32_768);
}

#[test]
fn known_context_window_maps_known_models() {
    assert_eq!(known_context_window("deepseek-v4-flash"), Some(1_000_000));
    assert_eq!(known_context_window("deepseek-chat"), Some(128_000));
    assert_eq!(known_context_window("gpt-4o"), Some(200_000));
    // v1.0.69: the unknown-model fallback is 32k, not 8k. The window sizes
    // the usable history budget, and an under-sized budget silently
    // destroys the conversation instead of failing loudly.
    assert_eq!(known_context_window("some-local-model"), Some(32_768));
    assert_eq!(known_context_window(""), None);
}

#[test]
fn known_context_window_covers_2026_flagships_and_flash_tiers() {
    // v1.1.22: the models a 2026 install actually points at. A Flash tier
    // ships the flagship window; it is cheaper per token, not shorter.
    assert_eq!(known_context_window("MiniMax-M4"), Some(1_000_000));
    assert_eq!(known_context_window("MiniMax-M4-Flash"), Some(1_000_000));
    assert_eq!(known_context_window("qwen3.8-max"), Some(262_144));
    assert_eq!(known_context_window("qwen-flash"), Some(262_144));
    assert_eq!(known_context_window("glm-5"), Some(200_000));
    assert_eq!(known_context_window("kimi-k3"), Some(262_144));
    assert_eq!(known_context_window("gemini-3-flash"), Some(1_048_576));
    assert_eq!(known_context_window("deepseek-v4.1-flash"), Some(1_000_000));
    assert_eq!(known_context_window("claude-4.5-sonnet"), Some(200_000));
    // The LOCAL 8B build must not be caught by the cloud Qwen rule.
    assert_eq!(known_context_window("qwen3:8b"), Some(32_768));
    assert_eq!(known_context_window("qwen3-8b"), Some(32_768));
}

#[test]
fn known_context_window_covers_current_local_models() {
    // v1.0.69: local models must get a realistic window so they behave
    // like cloud models. The old table answered 8k for llama3 and for
    // every unlisted model, which left a usable history of ~3.9k tokens.
    assert_eq!(known_context_window("llama3.1:8b"), Some(128_000));
    assert_eq!(known_context_window("llama3.2:1b"), Some(128_000));
    assert_eq!(known_context_window("llama3:8b"), Some(8_000));
    assert_eq!(known_context_window("llama4:scout"), Some(128_000));
    assert_eq!(known_context_window("qwen3:8b"), Some(32_768));
    assert_eq!(known_context_window("qwen3-coder:30b"), Some(262_144));
    assert_eq!(known_context_window("qwen2.5:7b"), Some(32_768));
    assert_eq!(known_context_window("gpt-oss:20b"), Some(131_072));
    assert_eq!(known_context_window("devstral:latest"), Some(131_072));
    assert_eq!(known_context_window("gemma3:12b"), Some(128_000));
    assert_eq!(known_context_window("phi3:mini"), Some(128_000));
    assert_eq!(known_context_window("phi4:latest"), Some(16_000));
    assert_eq!(known_context_window("mistral:7b"), Some(32_768));
    assert_eq!(known_context_window("codestral:latest"), Some(131_072));
    assert_eq!(known_context_window("deepseek-r1:7b"), Some(128_000));
}

#[test]
fn v103_known_context_window_covers_frontier_models() {
    assert_eq!(known_context_window("kimi-k3.1pro"), Some(262_144));
    assert_eq!(known_context_window("kimi-k3"), Some(262_144));
    assert_eq!(known_context_window("glm-5.3flash"), Some(200_000));
    assert_eq!(known_context_window("glm-5.5"), Some(200_000));
    assert_eq!(known_context_window("qwen4-max"), Some(262_144));
    assert_eq!(known_context_window("gpt-6.2"), Some(400_000));
    assert_eq!(known_context_window("chatgpt-6.2"), Some(400_000));
    assert_eq!(known_context_window("claude-opus-5.5"), Some(200_000));
    assert_eq!(known_context_window("gemini-4-harbin"), Some(1_048_576));
    assert_eq!(known_context_window("deepseek-v4"), Some(128_000));
}

// v1.0.125 (P1-3): the v4 family is recognised structurally, not by the
// single substring "v4-flash". These ids all fell through to the 128K
// alias branch in 1.0.124 while their real window is 1M.
#[test]
fn v4_family_flash_and_pro_are_one_million() {
    assert_eq!(known_context_window("deepseek-v4.1-flash"), Some(1_000_000));
    assert_eq!(known_context_window("deepseek-v4-flash"), Some(1_000_000));
    assert_eq!(
        known_context_window("deepseek-v4.2-flash-0901"),
        Some(1_000_000)
    );
    assert_eq!(known_context_window("deepseek-v4-pro"), Some(1_000_000));
    assert_eq!(known_context_window("deepseek-v4_2-pro"), Some(1_000_000));
    assert_eq!(known_context_window("DeepSeek-V4.1-Flash"), Some(1_000_000));
    // Version token must be a token: `v40` is not the v4 generation.
    assert_eq!(known_context_window("deepseek-v40-flash"), Some(128_000));
    // The bare alias stays where it was.
    assert_eq!(known_context_window("deepseek-v4"), Some(128_000));
    assert_eq!(known_context_window("deepseek-chat"), Some(128_000));
    assert_eq!(known_context_window("deepseek-reasoner"), Some(128_000));
}

#[test]
fn load_missing_file_returns_err() {
    let path = Path::new("definitely_missing_config.toml");
    assert!(Config::load(path).is_err());
}

#[test]
fn load_auto_prefers_user_config_then_exe_dir() {
    let cfg = Config::load_auto();
    // resolves from ~/.close-code/config.toml, else cwd/exe close.toml
    // (has deepseek + ollama), else defaults — either way providers parse.
    assert!(!cfg.providers.is_empty());
}

// ---- v3.0.6 P1: the config round-trip keeps unknown keys -------------

fn cfg_tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "close_cfg_unknown_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The reported bug: the file held a table this build does not know (here
/// another tool's `[mytool]`, plus an extra key inside `[tools]`), and the
/// next settings save rewrote the document from the struct and deleted both.
#[test]
fn a_save_keeps_unknown_top_level_and_section_keys() {
    let dir = cfg_tmp_dir("keep");
    let path = dir.join("config.toml");
    let mut cfg = Config::default();
    cfg.kernel.max_tasks = 7;
    cfg.save(&path).expect("first save");

    // Hand-edit the file the way a user would.
    let mut raw = std::fs::read_to_string(&path).expect("read");
    raw.push_str("\n[mytool]\nendpoint = \"http://127.0.0.1:9999\"\n");
    let mut doc: toml::Value = toml::from_str(&raw).expect("parse");
    let tools = doc
        .as_table_mut()
        .expect("root table")
        .entry("tools".to_string())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    tools
        .as_table_mut()
        .expect("[tools] is a table")
        .insert("my_extra_knob".to_string(), toml::Value::Integer(5));
    std::fs::write(&path, toml::to_string_pretty(&doc).expect("render")).expect("write");

    // A later save from the struct must not delete what it does not know.
    cfg.kernel.max_tasks = 9;
    cfg.save(&path).expect("second save");
    let after: toml::Value =
        toml::from_str(&std::fs::read_to_string(&path).expect("read back")).expect("parse back");
    assert_eq!(
        after
            .get("mytool")
            .and_then(|t| t.get("endpoint"))
            .and_then(|v| v.as_str()),
        Some("http://127.0.0.1:9999"),
        "an unknown top-level table must survive a save"
    );
    assert_eq!(
        after
            .get("tools")
            .and_then(|t| t.get("my_extra_knob"))
            .and_then(|v| v.as_integer()),
        Some(5),
        "an unknown key inside a known section must survive a save"
    );
    assert_eq!(
        after
            .get("kernel")
            .and_then(|t| t.get("max_tasks"))
            .and_then(|v| v.as_integer()),
        Some(9),
        "known keys still follow the struct"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The other half of the rule: a KNOWN key the struct no longer carries is
/// a removal, not an unknown key to preserve.
#[test]
fn a_save_honours_the_removal_of_a_known_section() {
    let dir = cfg_tmp_dir("remove");
    let path = dir.join("config.toml");
    let mut cfg = Config::default();
    cfg.model = Some(ModelConfig::default());
    cfg.save(&path).expect("first save");
    assert!(std::fs::read_to_string(&path).unwrap().contains("[model]"));

    cfg.model = None;
    cfg.save(&path).expect("second save");
    let after: toml::Value =
        toml::from_str(&std::fs::read_to_string(&path).expect("read back")).expect("parse");
    assert!(
        after.get("model").is_none(),
        "a cleared [model] must stay cleared, not be resurrected from the file"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The known-key list must cover every field the struct serializes, or a new
/// field would silently be treated as unknown (and could never be removed).
#[test]
fn the_known_key_list_covers_every_serialized_top_level_key() {
    let doc = toml::to_string_pretty(&Config::default()).expect("serialize");
    let table: toml::Table = toml::from_str(&doc).expect("parse");
    for key in table.keys() {
        assert!(
            KNOWN_TOP_LEVEL_KEYS.contains(&key.as_str()),
            "Config serializes {key:?} but KNOWN_TOP_LEVEL_KEYS does not list it"
        );
    }
    // And nothing listed there is bogus: every entry must be a real field
    // (a typo here would resurrect removed keys).
    for key in KNOWN_TOP_LEVEL_KEYS {
        assert!(
            table.contains_key(*key)
                || *key == "model"
                || *key == "endpoint_windows"
                || *key == "endpoint_window_caps"
                || *key == "vendors"
                || *key == "image"
                || *key == "storage"
                || *key == "net"
                || *key == "keyring"
                || *key == "advisor",
            "{key} is not a field of Config"
        );
    }
}

/// Two concurrent saves must not share a temp file.
#[test]
fn concurrent_saves_never_share_a_temporary_file() {
    let dir = cfg_tmp_dir("tmp");
    let path = dir.join("config.toml");
    let (a, fa) = Config::claim_tmp(&path).expect("first temp");
    let (b, fb) = Config::claim_tmp(&path).expect("second temp");
    assert_ne!(a, b, "two saves must never be handed the same temp path");
    drop(fa);
    drop(fb);
    std::fs::remove_dir_all(&dir).ok();
}

/// v3.0.6: what an ILLEGAL value does, pinned. A value of the wrong type is a
/// parse error the write path refuses -- never a silent substitute, because
/// the substitute would then be written back as if the user had chosen it.
#[test]
fn a_type_invalid_value_is_refused_instead_of_clamped() {
    let mut cfg = Config::default();
    cfg.model = Some(ModelConfig::default());
    let mut doc: toml::Value =
        toml::from_str(&toml::to_string_pretty(&cfg).expect("serialize")).expect("parse");
    doc["kernel"]["max_tasks"] = toml::Value::String("lots".into());
    let raw = toml::to_string_pretty(&doc).expect("render");
    let parsed = toml::from_str::<Config>(&raw);
    assert!(
        parsed.is_err(),
        "a string where a number belongs must fail to parse: {raw}"
    );
}

/// ...while a semantically odd but type-valid value keeps its documented
/// answer: an unknown ladder is IGNORED (defaults), not silently squeezed
/// into range, so the settings pane can show the value the user typed.
#[test]
fn an_impossible_context_ladder_falls_back_to_the_defaults() {
    let mut tools = ToolConfig::default();
    tools.context_warn_pct = 90;
    tools.context_compact_pct = 20;
    tools.context_reset_pct = 99;
    let t = tools.context_thresholds();
    assert_eq!(t, crate::context_budget::Thresholds::default());
    assert_eq!(
        tools.context_warn_pct, 90,
        "the typed value is not rewritten"
    );
}

#[test]
fn save_and_reload_roundtrip() {
    let dir = std::env::temp_dir().join(format!("close_cfg_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("test.toml");
    let cfg = Config {
        kernel: KernelConfig {
            max_tasks: 42,
            mem_limit_mb: 16,
        },
        ..Config::default()
    };
    cfg.save(&path).unwrap();
    let loaded = Config::load(&path).unwrap();
    assert_eq!(loaded.kernel.max_tasks, 42);
    assert_eq!(loaded.kernel.mem_limit_mb, 16);
    std::fs::remove_dir_all(&dir).ok();
}

/// v3.0.10 (core hunt III): [image] values go through the same ${VAR}
/// expansion as every other provider-shaped section.
#[test]
fn image_provider_values_expand_environment_variables() {
    let _g = crate::test_support::lock_env();
    let dir = cfg_tmp_dir("image_env");
    let path = dir.join("config.toml");
    std::env::set_var("CLOSE_TEST_IMAGE_KEY_3", "sk-image-env");
    std::env::set_var("CLOSE_TEST_IMAGE_HOST_3", "img.example.com");
    let mut cfg = Config::default();
    cfg.image.api_key = "${CLOSE_TEST_IMAGE_KEY_3}".into();
    cfg.image.base_url = "https://${CLOSE_TEST_IMAGE_HOST_3}/v1".into();
    cfg.save_plaintext(&path).expect("write config");

    let loaded = Config::load(&path).expect("load config");
    std::env::remove_var("CLOSE_TEST_IMAGE_KEY_3");
    std::env::remove_var("CLOSE_TEST_IMAGE_HOST_3");
    assert_eq!(
        loaded.image.api_key, "sk-image-env",
        "[image].api_key placeholder was sent literally"
    );
    assert_eq!(
        loaded.image.base_url, "https://img.example.com/v1",
        "[image].base_url placeholder was sent literally"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// v3.0.6 (P2): `load_auto` resolves every `api_key_ref` through the OS
/// keychain, so probing for a Python executable could unlock it. The
/// preference loader reads the same files and touches no secret.
#[test]
fn the_preference_loader_does_not_resolve_key_references() {
    let dir = cfg_tmp_dir("prefs");
    let path = dir.join("config.toml");
    let mut cfg = Config::default();
    cfg.model = Some(ModelConfig::default());
    cfg.save_plaintext(&path).expect("write a config");
    let mut raw = std::fs::read_to_string(&path).expect("read");
    raw = raw.replace("api_key_ref = ", "# ");
    raw.push_str("api_key_ref = \"keyring:model\"\n");
    std::fs::write(&path, &raw).expect("write the reference");

    let loaded = Config::load_without_secrets(&path).expect("parse without secrets");
    assert!(
        loaded.key_errors.is_empty(),
        "no keychain resolution may run here: {:?}",
        loaded.key_errors
    );
    assert!(
        loaded
            .model
            .as_ref()
            .map(|m| m.api_key.is_empty())
            .unwrap_or(false),
        "the reference must stay a reference"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn env_source_parses() {
    // no env set → returns defaults without error
    let src = EnvSource;
    let cfg = src.load().unwrap();
    assert!(cfg.runtime.workers >= 1);
}

/// v1.0.95 (audit BUG-06): the shipped example config must be real TOML.
///
/// It used to contain `api_key = ***`, which is not a TOML value at all —
/// so copy-pasting the example, which is exactly what it exists for, made
/// the app fail to load its own configuration.
#[test]
fn the_example_config_parses_as_toml() {
    let raw = include_str!("../../../config.example.toml");
    let v: toml::Value = toml::from_str(raw).expect("config.example.toml must be valid TOML");

    let model = v
        .get("model")
        .expect("example config needs a [model] table");
    let key = model
        .get("api_key")
        .and_then(|k| k.as_str())
        .expect("[model].api_key must be a quoted string, not a placeholder");
    assert!(
        key.is_empty(),
        "the example must not ship a key-looking placeholder, found {key:?}"
    );
    assert!(
        !raw.contains("***"),
        "no invalid TOML placeholder may creep back in"
    );
    assert!(
        model.get("provider").and_then(|p| p.as_str()).is_some(),
        "[model].provider must be a string"
    );

    // Prove the assertion above can actually fail: the pre-1.0.95 text was
    // not parseable TOML, so this must error.
    assert!(
        toml::from_str::<toml::Value>("[model]\napi_key = ***\n").is_err(),
        "`api_key = ***` must be rejected by a TOML parser"
    );
}

/// v3.0 R13-C-1: every example config that ships must LOAD, not merely be
/// valid TOML.
///
/// The old test above parsed config.example.toml as `toml::Value`, which is
/// happy with a file that has no [kernel]/[runtime]/[plugins]/[providers] —
/// the exact file this repo shipped. `Config::load` was not happy: it
/// errored, `load_auto` swallowed the error, and the user got defaults.
#[test]
fn every_shipped_example_config_parses_as_a_full_config() {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if depth > 3 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                // The build output is not part of the shipped examples.
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name == "target" || name == ".git" || name == "node_modules" {
                    continue;
                }
                walk(&path, depth + 1, out);
            } else if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".example.toml"))
            {
                out.push(path);
            }
        }
    }

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("close-core lives one level under the repo root")
        .to_path_buf();
    let mut files = Vec::new();
    walk(&repo_root, 0, &mut files);
    assert!(
        files.iter().any(|p| p.ends_with("config.example.toml")),
        "the root config.example.toml must be among the shipped examples, found {files:?}"
    );
    for path in &files {
        let loaded = Config::load(path).unwrap_or_else(|e| {
            panic!(
                "{} must load as a full Config, not just as TOML: {e}",
                path.display()
            )
        });
        assert!(!loaded.providers.is_empty() || loaded.providers.is_empty());
    }
}

/// v3.0 R13-C-1: a file that exists but lacks a required table must be an
/// error the app can REPORT — not a silent fallback to defaults.
#[test]
fn a_config_missing_a_required_table_is_still_an_error() {
    let dir = std::env::temp_dir().join(format!("close_badcfg_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    std::fs::write(&path, "[model]\nprovider = \"deepseek\"\n").unwrap();

    // The parser refuses it…
    let err = Config::load(&path).expect_err("a half config must not load");
    let text = format!("{err:#}");
    assert!(text.contains("missing field"), "{text}");

    // …and `load_auto` says so instead of returning defaults in silence.
    let saved = std::env::var_os("CLOSE_CODE_HOME");
    std::env::set_var("CLOSE_CODE_HOME", &dir);
    Config::invalidate_cache();
    let _ = Config::load_auto();
    let reported = Config::last_load_error();
    std::env::remove_var("CLOSE_CODE_HOME");
    if let Some(v) = saved {
        std::env::set_var("CLOSE_CODE_HOME", v);
    }
    Config::invalidate_cache();
    let reported = reported.expect("load_auto must record why it fell back");
    assert!(reported.contains("config.toml"), "{reported}");
    assert!(reported.contains("missing field"), "{reported}");
    let _ = std::fs::remove_dir_all(&dir);
}
