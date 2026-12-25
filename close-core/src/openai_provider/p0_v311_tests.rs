use super::*;

#[test]
fn prompt_inject_with_vision_keeps_the_user_text_and_images() {
    let req = crate::provider::ChatRequest {
        model: "llama-3-8b".into(),
        messages: vec![crate::provider::ChatMessage::user(
            "look at this screenshot",
        )],
        tools: vec![],
        max_tokens: None,
        temperature: None,
        reasoning: true,
        reasoning_effort: None,
        vision: vec![crate::provider::VisionContent {
            mime: "image/png".into(),
            base64: "aGVsbG8=".into(),
            offloaded: false,
        }],
    };
    let (_, wire) = build_wire_request(&req, "https://api.example.com/v1", false, "none");
    let last = wire.messages.last().expect("a user message");
    let parts = last
        .content
        .as_array()
        .expect("rationale+vision keeps the multimodal content array");
    let text = parts
        .iter()
        .find(|p| p["type"] == "text")
        .and_then(|p| p["text"].as_str())
        .unwrap_or("");
    assert!(
        text.contains("look at this screenshot"),
        "user text was lost: {parts:?}"
    );
    assert!(
        text.contains("think step by step"),
        "prompt injection was lost: {parts:?}"
    );
    let has_image = parts.iter().any(|p| {
        p["type"] == "image_url"
            && p["image_url"]["url"]
                .as_str()
                .is_some_and(|u| u.contains("aGVsbG8="))
    });
    assert!(has_image, "attached image was lost: {parts:?}");
}
