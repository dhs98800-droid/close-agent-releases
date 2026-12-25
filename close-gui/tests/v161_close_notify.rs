//! v1.6.1 — completion summary + folded worker cards + fixed row menu.
//!
//! These pin the three patch behaviours:
//!   * a finished worker is folded into the Close chat (persisted, expandable);
//!   * the item summary turn fires once, only after every task is done/reviewed;
//!   * the row "..." menu is body-level, so the scrolling list cannot clip it.

use std::path::{Path, PathBuf};

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}
fn src(name: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name))
        .unwrap_or_else(|e| panic!("read {name}: {e}"))
}

#[test]
fn a_finished_worker_folds_into_the_close_chat() {
    let rt = src("runtime.rs");
    assert!(rt.contains("fold_close_task"), "no folding helper");
    assert!(rt.contains("take_summary_token"), "no summary trigger");
    assert!(rt.contains("SUMMARY_PROMPT"), "no summary prompt");
    let app = close_gui::server::app_js_source();
    assert!(app.contains("\"[Close task finished]\""), "no fold marker");
    assert!(app.contains("function renderCloseFold("), "no fold renderer");
    assert!(app.contains("close-fold-open"), "the card cannot open the worker session");
    let css = web("style.css");
    assert!(css.contains(".close-fold"), "no folded-card styling");
    assert!(css.contains(".close-system-note"), "no completion notice styling");
}

/// v3.0.6 (I-75): this test used to assert that ANOTHER test's source text
/// contains `is_none()` — a claim about a string in a file, not about the
/// program. It now runs the scenario: a two-task item must produce exactly one
/// summary turn, and only after BOTH tasks are done/reviewed.
#[test]
fn the_summary_is_one_shot_and_waits_for_done() {
    use close_gui::items;

    let dir = std::env::temp_dir().join(format!(
        "close_v161_summary_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db = close_gui::db::Db::open_at(&dir.join("t.db")).expect("db");
    // One item owned by a Close conversation, with two dispatched tasks.
    let item = items::create_item_owned(&db, "Ship", "goal", "", "close-chat").expect("item");
    items::dispatch_task(&db, &item.id, "task-a", "one", "prompt").expect("dispatch a");
    items::dispatch_task(&db, &item.id, "task-b", "two", "prompt").expect("dispatch b");

    items::settle_task(&db, "task-a", "completed", "ok").expect("settle a");
    assert!(
        items::take_summary_token(&db, &item.id).expect("query").is_none(),
        "one of two tasks done: the summary turn must NOT fire yet"
    );

    items::settle_task(&db, "task-b", "completed", "ok").expect("settle b");
    assert_eq!(
        items::take_summary_token(&db, &item.id).expect("query").as_deref(),
        Some("close-chat"),
        "with every task settled, exactly one summary turn is released, for the owning chat"
    );
    assert!(
        items::take_summary_token(&db, &item.id).expect("query").is_none(),
        "and the token is single-use: a second review must not fire a second summary"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn the_row_menu_cannot_be_clipped_by_the_list() {
    let html = web("index.html");
    let list = html.find("id=\"session-list\"").expect("session list");
    let menu = html.find("id=\"row-menu\"").expect("body-level row menu");
    assert!(menu > list, "the menu must live outside the scrolling list");
    let app = close_gui::server::app_js_source();
    assert!(app.contains("function openRowMenu("), "no fixed-menu opener");
    assert!(!app.contains("rowActions.appendChild(menu)"), "the clipped inline menu is back");
    let css = web("style.css");
    let block = &css[css.find("#row-menu {").expect("row-menu css")..];
    let block = &block[..block.find('}').unwrap_or(block.len())];
    assert!(block.contains("position: fixed"), "the menu must be fixed, not list-relative");
}
