use super::*;

/// v3.1.2 (P2-5): stripping an embedded call must not flatten the rest of
/// the answer into one line.
#[test]
fn p2_5_embedded_call_removal_preserves_newlines_and_indentation() {
    let text = "Here is my plan:\n\n    let x = 1;\n\n```json\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"a.rs\"}}\n```\n\nAfter the call:\n    indented line\n";
    let known = vec!["read_file".to_string()];
    let (calls, cleaned) = extract_embedded_tool_calls(text, &known);
    assert_eq!(calls.len(), 1);
    assert!(
        cleaned.contains('\n'),
        "newlines were collapsed: {cleaned:?}"
    );
    assert!(
        cleaned.contains("    let x = 1;"),
        "indentation was collapsed: {cleaned:?}"
    );
    assert!(
        cleaned.contains("    indented line"),
        "trailing indentation was collapsed: {cleaned:?}"
    );
    assert!(!cleaned.contains("read_file"));
}

/// v3.1.2 (P2-7): the context_budget branch must reuse the call's registry
/// read guard, never take a second read() on the same parking_lot RwLock
/// while a writer may be queued (that deadlocks the turn).
#[test]
fn p2_7_context_budget_branch_does_not_take_a_second_registry_read_lock() {
    let src = include_str!("tools.rs");
    let anchor = "let opener = self.on_new_window.clone();";
    let at = src.find(anchor).expect("context_budget branch anchor");
    let last_code = src[..at]
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("//"))
        .unwrap_or("");
    assert!(
        !last_code.contains("let reg = self.tools.read();"),
        "nested read() on self.tools before the context_budget call: {last_code}"
    );
}

/// v3.1.2 (P2-4): a request that cannot be trimmed under the window is
/// refused locally with the numbers instead of being sent.
#[test]
fn p2_4_request_that_cannot_fit_is_refused_locally() {
    let msgs = vec![
        ChatMessage::system("SYS"),
        ChatMessage::user("x".repeat(20_000)),
    ];
    let err = ensure_request_fits(&msgs, 16)
        .expect_err("an over-window request must be refused before sending");
    let msg = err.to_string();
    assert!(msg.contains("over-window request"), "{msg}");
    assert!(ensure_request_fits(&msgs, 0).is_ok(), "0 means unlimited");
}

/// v3.1.2 (P2-4): the send path must call the fit gate on the final request
/// (the old code called wire_messages and dropped its answer).
#[test]
fn p2_4_send_path_checks_the_final_request_fits() {
    let src = include_str!("run_loop.rs");
    // The split put the turn loop in its own module, which holds production code only.
    let body = src;
    let needle = ["ensure_request_fits(&req_messages, ", "context_window)?;"].concat();
    assert!(
        body.contains(&needle),
        "the agent loop no longer checks the final request against the window before sending"
    );
}
