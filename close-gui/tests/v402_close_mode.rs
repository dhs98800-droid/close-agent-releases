//! v4.0.2 — Close (Beta) mode polish contracts.
//!
//! Pins the new session-scoped resync event, the stop controls and the i18n
//! coverage that the v4.0.2 Close-mode pass added. The twitch regressions
//! themselves live in v402_close_jitter.rs (they compile on 4.0.1).

use std::path::{Path, PathBuf};

use close_gui::events::AgentEvent;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn src(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {name}: {e}"))
}

#[test]
fn session_resync_needed_is_wire_scoped_to_one_conversation() {
    let evt = AgentEvent::SessionResyncNeeded {
        session_id: "close-owner-1".into(),
    };
    let value = serde_json::to_value(&evt).expect("event serializes");
    assert_eq!(value["type"], "session_resync_needed");
    assert_eq!(value["session_id"], "close-owner-1");
    assert!(
        value.get("task_id").is_none(),
        "the scoped resync names the conversation, not a turn: {value}"
    );
    let sse = evt.to_sse_data_with_session(|_| None);
    let parsed: serde_json::Value = serde_json::from_str(&sse).expect("sse json");
    assert_eq!(parsed["type"], "session_resync_needed");
    assert_eq!(parsed["session_id"], "close-owner-1");
    assert!(
        !sse.contains("\"type\":\"resync_needed\""),
        "it must not degrade into the global resync_needed event"
    );
}

#[test]
fn a_finished_close_worker_resyncs_only_its_owner() {
    let runtime = src("runtime.rs");
    let fold_at = runtime
        .find("fn fold_close_task(")
        .expect("fold_close_task must exist");
    let fold = &runtime[fold_at..];
    let end = fold.find("\nfn run_one_task_blocking").unwrap_or(fold.len());
    let body = &fold[..end];
    assert!(
        body.contains("AgentEvent::SessionResyncNeeded"),
        "fold_close_task must broadcast the session-scoped resync"
    );
    assert!(
        !body.contains("AgentEvent::ResyncNeeded { task_id: None }"),
        "a worker finishing must not force every open transcript to reload"
    );
    assert!(
        body.contains("owner.clone()") || body.contains("session_id: owner"),
        "the resync must name the conversation that owns the item"
    );
}

// v5.0.0 product decision reversal: Close is no longer labelled Beta. The
// original v4.0.2 contract required the Beta badge to stay on the Close entry
// and the rail; that assertion is INVERTED here (the test is kept, not
// deleted) while the Windows-safe rail / stop-control contracts still hold.
#[test]
fn close_entry_and_rail_carry_no_beta_badge_while_stop_controls_survive() {
    let html = web("index.html");
    assert!(
        !html.contains("data-i18n=\"close.beta\""),
        "the Close entry and rail must no longer carry a Beta badge in 5.0.0"
    );
    for marker in ["side-beta", "kind-beta", "close-rail-beta", "close-title-chip"] {
        assert!(
            !html.contains(marker),
            "index.html still carries the retired Beta marker {marker}"
        );
    }
    let dict = web("lang/en.json");
    assert!(
        !dict.contains("\"close.beta\":"),
        "the close.beta key must be removed from the English dictionary"
    );
    assert!(
        html.contains("id=\"close-rail-stop-all\""),
        "the rail header exposes the stop-all control"
    );
    let rail = web("close-rail.js");
    assert!(
        !rail.contains("\u{2318}") && !rail.contains('\u{2318}'),
        "no macOS command glyph in the rail"
    );
    assert!(
        rail.contains("cancelItemTask") && rail.contains("stopAllTasks"),
        "stop controls must go through the item-scoped cancel transport"
    );
    let sessions = web("app-sessions.js");
    assert!(
        sessions.contains("function cancelItemTask(")
            && sessions.contains("/api/items/")
            && sessions.contains("/tasks/")
            && sessions.contains("/cancel"),
        "the cancel helper must call the item task cancel route"
    );
    let ops = src("close_ops.rs");
    assert!(ops.contains("close_dispatch"), "dispatch tool must stay");
    assert!(ops.contains("runtime is not accepting tasks"), "cleanup path must stay");
}

#[test]
fn close_state_changes_reach_the_rail_without_a_transcript_reload() {
    let value = serde_json::to_value(AgentEvent::CloseStateChanged {
        session_id: "close-owner-1".into(),
    })
    .expect("event serializes");
    assert_eq!(value["type"], "close_state_changed");
    assert_eq!(value["session_id"], "close-owner-1");
    let shell = web("app-shell.js");
    assert!(
        shell.contains("case \"close_state_changed\":"),
        "the frontend must listen for close_state_changed"
    );
    let at = shell
        .find("case \"close_state_changed\":")
        .expect("case");
    let head: String = shell[at..].chars().take(600).collect();
    assert!(
        head.contains("CloseRail.refreshSoon") && head.contains("event.session_id === (currentSessionId"),
        "only the owning Close conversation refreshes its rail: {head}"
    );
    let runtime = src("runtime.rs");
    assert!(
        runtime.matches("AgentEvent::CloseStateChanged").count() >= 3,
        "the helper plus review start/end must broadcast close_state_changed"
    );
    assert!(
        runtime.matches("notify_close_state(").count() >= 5,
        "both needs_you transitions (approval and ask_user) must call the notifier"
    );
    assert!(
        runtime.contains("Approval needed for tool call: {}"),
        "the needs-you question copied into the brief/model surface must be English"
    );
    assert!(
        !runtime.contains("\u{5ba1}\u{6279}\u{5de5}\u{5177}\u{8c03}\u{7528}"),
        "no Chinese runtime text may leak into the model-visible brief"
    );
    let items = src("items.rs");
    assert!(
        items.contains("pub fn owner_for_task("),
        "runtime needs the task->owner lookup for scoped notifications"
    );
}

#[test]
fn close_stop_all_is_translated_and_only_english_ships() {
    let raw = web("lang/en.json");
    let dict: serde_json::Value = serde_json::from_str(&raw).expect("en.json parses");
    assert_eq!(dict["locale"], "en", "the only built-in dictionary is English");
    assert_eq!(dict["fallback"], "en", "missing keys fall back to English");
    assert!(
        dict["strings"]
            .get("close.rail.stopAll")
            .and_then(|v| v.as_str())
            .is_some(),
        "close.rail.stopAll must exist in the English dictionary"
    );
    assert!(
        !raw.chars().any(|c| {
            matches!(c,
                '\u{3000}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}'
                | '\u{ac00}'..='\u{d7af}' | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ffef}'
                | '\u{0400}'..='\u{04ff}')
        }),
        "the English dictionary must not contain CJK or Cyrillic text"
    );
    let web_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    for entry in std::fs::read_dir(&web_dir).expect("web dir").flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        assert!(
            !(name.starts_with("i18n-") && name.ends_with(".js")),
            "no per-locale overlay script ships any more: {name}"
        );
    }
    assert!(
        web("index.html").contains("data-i18n-title=\"close.rail.stopAll\""),
        "the stop-all button title must follow the UI language"
    );
}

#[test]
fn rail_scroll_and_patch_invariants_are_in_the_shipped_source() {
    let rail = web("close-rail.js");
    assert!(
        rail.contains("var prevScroll = bodyEl.scrollTop || 0;")
            && rail.contains("if (prevScroll) bodyEl.scrollTop = prevScroll;"),
        "a full redraw must preserve the rail's scroll position"
    );
    assert!(
        rail.contains("function patchItem(prev, item)"),
        "live result/brief updates must reconcile in place"
    );
    assert!(
        rail.contains("feed.refreshSeq"),
        "stale state responses must not overwrite newer ones"
    );
    assert!(
        rail.contains("function refreshSoon(delayMs)"),
        "event-driven rail refreshes must coalesce"
    );
    assert!(
        rail.contains("visibilitychange"),
        "a window returning from the background must refresh the rail"
    );
    let css = web("style.css");
    assert!(
        css.contains(".close-rail-body") && css.contains("scrollbar-gutter: stable"),
        "the rail reserves its scrollbar gutter so Windows scrollbars cannot shift it"
    );
    assert!(
        css.contains(".close-rail-task-stop"),
        "the stop control has a quiet style"
    );
}
