//! v1.1.22 UI contract — the three things this release added to the visible app.
//!
//! These are source-level assertions on purpose: they run in CI with no browser,
//! and each one names a behaviour that a later refactor could silently delete
//! (which is exactly what happened to the composer fold in 1.1.20).

use std::fs;

fn web(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

#[test]
fn the_turn_metrics_strip_has_all_four_numbers() {
    let html = web("index.html");
    assert!(html.contains("id=\"turn-metrics\""), "the strip must exist");
    for id in ["tm-ttft", "tm-rate", "tm-total", "tm-cache"] {
        assert!(html.contains(&format!("id=\"{id}\"")), "missing {id}");
    }
    let app = close_gui::server::app_js_source();
    assert!(app.contains("function turnMetricsSet(ev)"), "no painter");
    for field in ["ttft_ms", "prompt_tokens", "cache_read_tokens", "completion_tokens"] {
        assert!(
            app.contains(&format!("ev.{field}")),
            "turnMetricsSet does not read ev.{field}"
        );
    }
    assert!(
        app.contains("turnMetricsSet(event)"),
        "turn_stats never reaches the strip"
    );
}

#[test]
fn the_final_answer_folds_the_trace_above_it() {
    let app = close_gui::server::app_js_source();
    assert!(app.contains("function foldTraceForSummary()"), "no folder");
    // The call site is the contract: a folder that nothing calls is dead code.
    let call = app
        .find("foldTraceForSummary();")
        .expect("appendAssistant must call the folder");
    let append = app.find("function appendAssistant(text)").expect("appendAssistant");
    assert!(call > append, "the folder must be called from the answer path");
    // It must not delete evidence: only collapse.
    let body = &app[app.find("function foldTraceForSummary()").unwrap()..];
    let end = body.find("\nfunction ").unwrap_or(body.len());
    let body = &body[..end];
    assert!(body.contains("setGroupCollapsed"), "groups must collapse, not vanish");
    assert!(!body.contains("removeChild"), "the folder must never delete a card");
}

#[test]
fn advisor_advice_is_rendered_from_its_own_event() {
    let app = close_gui::server::app_js_source();
    assert!(
        app.contains("case \"advisor_consulted\""),
        "the event has no case in handleAgentEvent"
    );
    assert!(app.contains("function renderAdvisorChip(evt)"), "no chip renderer");
    let html = web("index.html");
    assert!(html.contains("id=\"turn-metrics\""), "footer anchor");
    // i18n: the built-in English dictionary carries the labels.
    let en = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/lang/en.json")).expect("lang/en.json");
    for key in ["metrics.ttft", "metrics.rate", "metrics.tokens", "metrics.cache", "advisor.chip"] {
        let needle = format!("\"{key}\"");
        assert!(en.contains(&needle), "{key} must exist in the English dictionary");
    }
}

#[test]
fn the_strip_and_chip_use_role_tokens_not_raw_pixels() {
    let css = web("style.css");
    for sel in [".turn-metrics", ".advisor-chip-head", ".advisor-chip-body"] {
        assert!(css.contains(sel), "missing {sel}");
    }
    // The repo-wide gate in v130_ui_contract already bans Npx; this pins the
    // two new blocks to a role token so a later copy-paste cannot reintroduce it.
    let block = &css[css.find(".advisor-chip-head {").expect("chip block")..];
    let block = &block[..block.find('}').unwrap_or(block.len())];
    assert!(block.contains("border-radius: var(--r-pill)"), "chip radius must be a token");
}

#[test]
fn the_advisor_pane_is_a_real_switcher() {
    let html = web("index.html");
    assert!(html.contains("data-tab=\"advisor\""), "no settings tab");
    assert!(html.contains("data-pane=\"advisor\""), "no pane");
    for id in ["adv-enabled", "adv-profile", "adv-save", "adv-status"] {
        assert!(html.contains(&format!("id=\"{id}\"")), "missing control {id}");
    }
    // v1.2.1: the cadence is NOT user-tunable. A pane that grows these back is
    // the exact complaint this release answered.
    for gone in ["adv-mode", "adv-budget", "adv-interval"] {
        assert!(!html.contains(&format!("id=\"{gone}\"")), "{gone} must not be user-tunable");
    }
    let app = close_gui::server::app_js_source();
    assert!(app.contains("function loadAdvisor()"), "no loader");
    assert!(app.contains("function saveAdvisor()"), "no saver");
    assert!(app.contains("\"/api/advisor\""), "the pane must talk to the real endpoint");
    assert!(app.contains("loadAdvisor();"), "opening Settings must load the advisor");
    // The worker itself must be unselectable: choosing it is refused at load.
    // v3.0.5 (B-16): and so must a DIFFERENT profile that carries the worker's
    // own MODEL - the same self-review under another name.
    assert!(
        app.contains("o.disabled = same"),
        "the worker (and its model) must not be selectable"
    );
    assert!(
        app.contains("p.is_worker || p.is_worker_model"),
        "the same-model profile must be marked as invalid, not offered quietly"
    );
}

#[test]
fn the_metrics_strip_appears_with_the_task_and_never_hides_again() {
    let app = close_gui::server::app_js_source();
    assert!(app.contains("function turnMetricsShow()"), "no shower");
    // v1.2.1: it must wait for the composer to sink — never float on the
    // empty screen, where the composer is centred.
    assert!(
        app.contains("if (stage && stage.classList.contains(\"is-empty\")) return;"),
        "the strip must not show while the empty screen is up"
    );
    let call = app.find("turnMetricsShow();").expect("setHasMessages must show the strip");
    let sink = app.find("function setHasMessages(v)").expect("setHasMessages");
    assert!(call > sink, "the strip must be shown by the layout change, not before it");
    // Nothing may re-hide it: a readout that disappears is the complaint.
    assert!(!app.contains("turn-metrics\").classList.add(\"hidden\")"), "the strip must never hide");
}


#[test]
fn v131_metrics_are_per_conversation_and_live() {
    let app = close_gui::server::app_js_source();
    assert!(app.contains("function applySessionMetrics("), "no per-session restore");
    assert!(app.contains("SESSION_METRICS_KEY"), "values must be cached per conversation");
    assert!(app.contains("function metricsTickStart()"), "no live tick");
    assert!(app.contains("liveRate * 0.72"), "the rate must be smoothed, not raw per batch");
    assert!(app.contains("applySessionMetrics(null, false)"), "a new empty chat must hide the strip");
    // The tick must start with the turn, not with the first text delta.
    assert!(app.contains("metricsTickStart();"), "the tick is never started");
    let html = web("index.html");
    assert!(html.contains("id=\"turn-metrics\""));
}


#[test]
fn v132_composer_status_follows_the_visible_session() {
    let app = close_gui::server::app_js_source();
    assert!(app.contains("function syncComposerForSession("), "no per-session composer sync");
    assert!(app.contains("/api/sessions/running"), "must ask the runtime who is running");
    // A status event from another conversation must not touch this button.
    assert!(
        app.contains("if (_stOwner && _stOwner !== currentSessionId) break;"),
        "status_changed must be scoped to the visible session"
    );
    assert!(
        app.contains("syncComposerForSession(currentSessionId);"),
        "switching conversations must rebuild the button state"
    );
}


#[test]
fn v133_reconnect_ttft_and_cache_are_truthful() {
    let app = close_gui::server::app_js_source();
    // A failed auxiliary request must not paint the connection chip.
    let soft = app.find("function softFail(").expect("softFail");
    let body = &app[soft..soft + 1200];
    assert!(!body.contains("\n  noteLinkTrouble();"), "softFail must not claim a lost connection");
    assert!(app.contains("noteLinkTrouble();"), "the SSE error path must still show it");
    // TTFT is stamped on the first token, not only at turn_stats.
    assert!(app.contains("function metricsFirstToken()"), "no first-token stamp");
    assert!(app.contains("metricsFirstToken();"), "it is never called");
    // Background recovery: timers throttle, counts must catch up on visibility.
    assert!(app.contains("visibilitychange"), "no visibility catch-up");
    // Cache numbers are auditable.
    assert!(app.contains("cached \" + cached + \" / prompt \""), "no raw cache tooltip");
}

