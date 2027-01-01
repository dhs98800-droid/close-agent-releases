use super::*;

fn msgs() -> Vec<ChatMessage> {
    vec![
        ChatMessage::user("\u{8bf7}\u{628a} docs \u{4e0b}\u{7684}\u{8fc7}\u{671f}\u{6587}\u{4ef6}\u{5f52}\u{6863}\u{ff0c}\u{5fc5}\u{987b}\u{4fdd}\u{7559}\u{539f}\u{59cb}\u{8def}\u{5f84}\u{6620}\u{5c04}"),
        ChatMessage::assistant("\u{5148}\u{770b}\u{76ee}\u{5f55}\u{3002}"),
        ChatMessage::tool(
            "t1".to_string(),
            "list_dir".to_string(),
            "error: permission denied".to_string(),
        ),
        ChatMessage::assistant("\u{5f52}\u{6863}\u{5b8c}\u{6210}\u{ff0c}\u{5df2}\u{5199}\u{5165} desktop-move-log.md"),
        ChatMessage::user("\u{53e6}\u{5916}\u{4e0d}\u{8981}\u{5220}\u{4efb}\u{4f55}\u{4e1c}\u{897f}"),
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
    assert!(text.contains("\u{5f52}\u{6863}"), "goal missing");
    assert!(text.contains("\u{4e0d}\u{8981}\u{5220}"), "pending ask missing");
    assert!(text.contains("permission denied"), "blocker missing");
}
