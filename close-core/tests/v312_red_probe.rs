//! v3.1.2 red probe: compaction engine + token meter + memory tools.
//! Fails on the 7ced90f baseline (modules absent) and passes on this branch.

use close_core::compaction_engine::{
    CompactionCall, CompactionEngine, CompactionSession, CompactionTrigger, DeterministicSummarizer,
    CancelToken, ManualCompactionErrorCode, ModelInfo,
    execute_compact_command, resolve_prune_config, prune_text,
};
use close_core::provider::ChatMessage;
use close_core::token_meter::{
    context_pressure_projection, GridImagePricing, ImageOffloadTarget, ImageRequestPricing,
    ReplayTokenMeter, estimate_message, grid_image_tokens, MeterEvent, RequestEnvelope,
};

fn session_with_pressure(provider: &str, model: &str) -> (CompactionSession, RequestEnvelope) {
    let hdr = RequestEnvelope::new(provider, model);
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS"));
    s.append_request_header(hdr.clone());
    s.append_user(ChatMessage::user("q".repeat(1600)), vec![]);
    s.append_assistant(1, 1, ChatMessage::assistant("a".repeat(1600)), None);
    s.start_turn(1);
    (s, hdr)
}

#[test]
fn compaction_engine_region_lock_prune_offload_and_manual_codes() {
    let engine = CompactionEngine::default_engine();
    let (mut s, hdr) = session_with_pressure("p", "m");
    let cancel = CancelToken::new();
    let tools = Vec::new();
    let summarizer = DeterministicSummarizer;
    let call = CompactionCall::new(&summarizer, &cancel, &tools).with_header(&hdr);
    let result = engine.compact_region(&mut s, 2, 2, &call).expect("region compaction");
    assert_eq!(result.shadowed_seqs, vec![2]);
    assert!(s.inspect_entry_state().unmatched_compaction_start.is_none());

    // Image offload records durable targets.
    let mut s2 = CompactionSession::new();
    s2.append_system(ChatMessage::system("SYS"));
    let u = s2.append_user(ChatMessage::user("see"), vec![
        close_core::token_meter::SurfaceImage::new("image/png", "AAAA"),
    ]);
    s2.append_image_offload(vec![ImageOffloadTarget { seq: u, image_indexes: vec![0] }]).unwrap();
    assert!(s2.surface()[1].images[0].offloaded);

    // Pruner config + text shrink.
    let cfg = resolve_prune_config(8192, 4096, 1024).unwrap();
    let pruned = prune_text(&"x".repeat(10_000), &cfg).unwrap().unwrap();
    assert!(pruned.contains("[... tool result middle pruned ...]"));

    // Manual compact_now on idle session reports a closed error code.
    let (mut busy, _) = session_with_pressure("p", "m");
    let err = engine.compact_now(&mut busy, &call, None).unwrap_err();
    assert_eq!(err.manual_code(), Some(ManualCompactionErrorCode::Busy));

    // Pressure policy uses per-model threshold from config JSON.
    let configured = CompactionEngine::from_json(&serde_json::json!({
        "thresholdRatio": 0.8, "headroomTokens": 0, "retainRatio": 0.1
    })).unwrap();
    let (mut s3, hdr3) = session_with_pressure("p", "m");
    let call3 = CompactionCall::new(&summarizer, &cancel, &tools)
        .with_header(&hdr3)
        .with_model_info(ModelInfo { context_window: Some(1000), default_max_tokens: Some(0) });
    let out = configured.compact_if_needed(&mut s3, CompactionTrigger::Pressure, &call3).unwrap();
    assert!(out.is_some());
    let _ = execute_compact_command(&engine, &mut CompactionSession::new(), &call, "", None);
}

#[test]
fn token_meter_replay_and_image_pricing() {
    let hdr = RequestEnvelope::new("p", "m");
    let events = vec![
        MeterEvent::RequestHeader { seq: 0, header: hdr.clone() },
        MeterEvent::SurfaceAppend { seq: 1, message: ChatMessage::system("sys"), images: vec![] },
        MeterEvent::SurfaceAppend { seq: 2, message: ChatMessage::user("hello there"), images: vec![] },
        MeterEvent::AssistantMessage {
            seq: 3, turn: 1, step: 1, message: ChatMessage::assistant("ok"), images: vec![],
            usage: Some(close_core::provider::TokenUsage { prompt_tokens: 500, completion_tokens: 10, cache_read_tokens: 100, cache_creation_tokens: 0 }),
        },
    ];
    let meter = ReplayTokenMeter::replay(&events).unwrap();
    let m = meter.measure(None, None);
    assert!(m.total_tokens >= 500 && m.nodes.len() == 3);
    let projected = context_pressure_projection(&events).unwrap();
    assert_eq!(projected.projected_tokens.is_some(), true);
    let pricing = GridImagePricing::for_model(true);
    assert_eq!(pricing.price_images(&[close_core::token_meter::ImageRef {
        id: "i".into(), mime: "image/png".into(), width: 100, height: 100, offloaded: false,
    }])[0].visual_tokens, 184);
    assert!(grid_image_tokens(1024, 1024) <= 1024);
    assert!(estimate_message(&ChatMessage::user("hello")) > 0);
}

#[test]
fn memory_tools_registered_on_shared_surface() {
    let reg = close_core::tool::ToolRegistry::new();
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(close_core::memory_store::MemoryStore::open(dir.path()).unwrap());
    close_core::memory_tools::register_memory_tools(&reg, close_core::memory_tools::MemoryToolContext::new(store));
    for name in ["memory_write", "memory_search", "memory_list", "memory_delete"] {
        assert!(reg.has(name), "missing {name}");
    }
}
