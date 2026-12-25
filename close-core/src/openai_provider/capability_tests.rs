#[test]
fn split_host_port_handles_common_forms() {
    assert_eq!(
        super::split_host_port("http://127.0.0.1:11434/v1"),
        Some(("127.0.0.1".into(), Some(11434)))
    );
    assert_eq!(
        super::split_host_port("https://api.deepseek.com/v1"),
        Some(("api.deepseek.com".into(), None))
    );
    assert_eq!(
        super::split_host_port("api.openai.com"),
        Some(("api.openai.com".into(), None))
    );
    assert_eq!(
        super::split_host_port("https://user:pw@host.example:8443/x"),
        Some(("host.example".into(), Some(8443)))
    );
    assert_eq!(
        super::split_host_port("http://[::1]:11434/v1"),
        Some(("::1".into(), Some(11434)))
    );
    assert_eq!(super::split_host_port(""), None);
}

#[test]
fn ollama_detection_is_exact() {
    // v1.0.72 (audit P1-3): `contains("ollama")` matched a plain-OpenAI
    // proxy whose host merely started with the word.
    assert!(super::is_ollama("http://127.0.0.1:11434/v1"));
    assert!(super::is_ollama("http://localhost:11434"));
    assert!(super::is_ollama("http://ollama:11434/v1"));
    assert!(super::is_ollama("https://ollama.internal.example"));
    assert!(!super::is_ollama("https://ollama-proxy.corp.example/v1"));
    assert!(!super::is_ollama("https://api.example.com/ollama-mirror"));
    assert!(!super::is_ollama("https://api.deepseek.com/v1"));
}

#[test]
fn vendor_error_table_explains_real_causes() {
    // v1.0.72 (audit G5/P1-11): the generic "Request rejected (400)" forced
    // users to decode vendor JSON by hand.
    assert!(
        super::vendor_hint(r#"{"error":{"code":"1211","message":"model not found"}}"#)
            .unwrap()
            .contains("model name does not exist")
    );
    assert!(
        super::vendor_hint(r#"{"error":{"code":1113,"message":"balance"}}"#)
            .unwrap()
            .contains("balance")
    );
    assert!(
        super::vendor_hint(r#"{"error":{"message":"invalid_api_key"}}"#)
            .unwrap()
            .contains("API key")
    );
    assert!(
        super::vendor_hint(r#"{"error":{"code":"insufficient_quota"}}"#)
            .unwrap()
            .contains("no quota")
    );
    assert!(super::vendor_hint("totally unrelated").is_none());
}

#[test]
fn vendor_hint_wins_over_generic_status_text() {
    let e = super::map_http_err_body(
        "https://open.bigmodel.cn/api/paas/v4",
        400,
        r#"{"error":{"code":"1211","message":"model not found"}}"#,
    )
    .to_string();
    assert!(e.contains("model name does not exist"), "got: {e}");
    assert!(
        !e.starts_with("Request rejected"),
        "generic text must not win: {e}"
    );
}

#[test]
fn reasoning_capable_name_registry() {
    assert!(super::reasoning_capable("deepseek-v4-pro"));
    assert!(super::reasoning_capable("deepseek-reasoner"));
    assert!(super::reasoning_capable("qwq-32b"));
    assert!(super::reasoning_capable("qwen3:4b"));
    assert!(super::reasoning_capable("o3-mini"));
    assert!(super::reasoning_capable("claude-3.7-sonnet"));
    assert!(super::reasoning_capable("gemini-2.5-pro"));
    assert!(!super::reasoning_capable("gpt-4o"));
    assert!(!super::reasoning_capable("qwen2.5:0.5b"));
}
