use super::*;

fn msgs() -> Vec<ChatMessage> {
    vec![
        ChatMessage::user("请把 docs 下的过期文件归档，必须保留原始路径映射"),
        ChatMessage::assistant("先看目录。"),
        ChatMessage::tool(
            "t1".to_string(),
            "list_dir".to_string(),
            "error: permission denied".to_string(),
        ),
        ChatMessage::assistant("归档完成，已写入 desktop-move-log.md"),
        ChatMessage::user("另外不要删任何东西"),
    ]
}

#[test]
fn checkpoint_has_all_eight_sections_in_order() {
    let m = msgs();
    let idx: Vec<usize> = (0..m.len()).collect();
    let text = checkpoint_summary(&m, &idx);
    let got = checkpoint_sections(&text);
    let want: Vec<String> = CHECKPOINT_SECTIONS.iter().map(|s| s.to_string()).collect();
    assert_eq!(got, want, "checkpoint lost or reordered a section");
}

#[test]
fn empty_index_still_emits_every_section() {
    let m = msgs();
    let text = checkpoint_summary(&m, &[]);
    assert_eq!(checkpoint_sections(&text).len(), 8);
    assert!(text.contains("(none)"), "empty sections must say (none)");
}

#[test]
fn checkpoint_keeps_goal_pending_and_blockers() {
    let m = msgs();
    let idx: Vec<usize> = (0..m.len()).collect();
    let text = checkpoint_summary(&m, &idx);
    assert!(text.contains("归档"), "goal missing");
    assert!(text.contains("不要删"), "pending ask missing");
    assert!(text.contains("permission denied"), "blocker missing");
}
