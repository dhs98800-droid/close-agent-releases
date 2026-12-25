//! v1.0.129 contract tests — complete bilingual UI and the floating approval
//! prompt. These read the shipped web assets directly, so they run without
//! Node, a browser or a live server.
//!
//! Every assertion here is revert-sensitive by construction:
//!   * dropping a translation key  -> the dictionary-parity test goes red;
//!   * adding a data-i18n key without a translation -> key-coverage goes red;
//!   * pinning a hardcoded English string back into the UI -> coverage goes red
//!     as soon as it is wired through data-i18n, and the "no leftover" test
//!     below pins the specific strings 1.0.128 shipped in English;
//!   * re-introducing a second prompt node or appending instead of replacing
//!     -> single-instance goes red;
//!   * removing the hide-on-success call -> dismiss goes red.

use std::collections::BTreeSet;
use std::path::PathBuf;

fn web(name: &str) -> String {
    // v3.0: the client is five slices now; asking for "app.js" means the whole
    // client as one document, which is what this helper's callers assert on.
    if name == "app.js" {
        return close_gui::server::app_js_source();
    }
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Parse one dictionary out of app.js. Keys are the only thing that matters;
/// values are prose and may contain anything.
fn dict_keys(app: &str, lang: &str) -> BTreeSet<String> {
    let header = format!("  {lang}: {{");
    let mut lines = app.lines();
    assert!(
        lines.any(|l| l == header),
        "app.js lost its `{lang}` dictionary header"
    );
    let mut keys = BTreeSet::new();
    for line in lines {
        let t = line.trim();
        if t == "}," || t == "}" {
            break;
        }
        if !t.starts_with('"') {
            continue;
        }
        let close = match t[1..].find('"') {
            Some(i) => i + 1,
            None => continue,
        };
        if !t[close + 1..].trim_start().starts_with(':') {
            continue;
        }
        keys.insert(t[1..close].to_string());
    }
    assert!(keys.len() > 100, "{lang} dictionary looks empty ({})", keys.len());
    keys
}

fn literal_t_keys(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(i) = rest.find("t(\"") {
        let before = rest[..i].chars().next_back();
        let after = &rest[i + 3..];
        rest = after;
        // Only a bare call: /\bt\("/. `insert("` also contains `t("`.
        if let Some(c) = before {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                continue;
            }
        }
        let Some(end) = after.find('"') else { break };
        let key = &after[..end];
        if key.is_empty() || key.contains(' ') {
            continue;
        }
        out.push(key.to_string());
    }
    out
}

#[test]
fn the_two_dictionaries_have_identical_keys() {
    let app = close_gui::server::app_js_source();
    let en = dict_keys(&app, "en");
    let zh = dict_keys(&app, "zh");
    let missing: Vec<_> = en.difference(&zh).collect();
    let extra: Vec<_> = zh.difference(&en).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "EN-only {missing:?} / ZH-only {extra:?} — a one-sided key falls back to the other language"
    );
}

#[test]
fn every_static_i18n_key_exists_in_both_dictionaries() {
    let html = web("index.html");
    let app = close_gui::server::app_js_source();
    let en = dict_keys(&app, "en");
    let zh = dict_keys(&app, "zh");
    let mut checked = 0usize;
    for attr in [
        "data-i18n=\"",
        "data-i18n-title=\"",
        "data-i18n-placeholder=\"",
        "data-i18n-aria-label=\"",
    ] {
        let mut rest = html.as_str();
        while let Some(i) = rest.find(attr) {
            let after = &rest[i + attr.len()..];
            let Some(end) = after.find('"') else { break };
            let key = &after[..end];
            rest = &after[end..];
            if key.is_empty() {
                continue;
            }
            assert!(en.contains(key), "index.html: {key} missing from EN");
            assert!(zh.contains(key), "index.html: {key} missing from ZH");
            checked += 1;
        }
    }
    assert!(checked > 150, "the sweep must read the real HTML, saw {checked}");
}

#[test]
fn every_literal_t_call_has_both_translations() {
    let app = close_gui::server::app_js_source();
    let en = dict_keys(&app, "en");
    let zh = dict_keys(&app, "zh");
    let mut checked = 0usize;
    for file in ["app.js", "tool_card.js", "workspace.js", "todo-panel.js", "subagent_group.js"] {
        for key in literal_t_keys(&web(file)) {
            // Dynamic families (t("effort." + x)) and the generic probe are not
            // literal keys.
            if key.ends_with('.') || !key.contains('.') {
                continue;
            }
            assert!(en.contains(&key), "{file}: t(\"{key}\") missing from EN");
            assert!(zh.contains(&key), "{file}: t(\"{key}\") missing from ZH");
            checked += 1;
        }
    }
    // Measured on 1.0.129: 288 literal keys. The floor is a sanity guard against
    // a silently broken scanner, not a target.
    assert!(checked > 250, "the sweep must see the real call sites, saw {checked}");
}

/// The exact strings that used to stay English in a Chinese UI. Each one is
/// now behind data-i18n; pinning the *pair* means "wired but untranslated"
/// cannot pass either.
#[test]
fn the_old_hardcoded_english_is_wired_through_i18n() {
    let html = web("index.html");
    let app = close_gui::server::app_js_source();
    let en = dict_keys(&app, "en");
    let zh = dict_keys(&app, "zh");
    for (marker, key) in [
        ("data-i18n=\"session.batch\"", "session.batch"),
        ("data-i18n=\"session.deleteSelected\"", "session.deleteSelected"),
        ("data-i18n=\"wizard.welcome\"", "wizard.welcome"),
        ("data-i18n=\"wizard.choose\"", "wizard.choose"),
        ("data-i18n=\"ws.term.stop\"", "ws.term.stop"),
        ("data-i18n-title=\"ws.nav.back\"", "ws.nav.back"),
        ("data-i18n-title=\"ws.nav.forward\"", "ws.nav.forward"),
        ("data-i18n-title=\"ws.nav.reload\"", "ws.nav.reload"),
        ("data-i18n-placeholder=\"set.ph.cwd\"", "set.ph.cwd"),
    ] {
        assert!(html.contains(marker), "index.html is missing {marker}");
        assert!(en.contains(key), "{key} missing from EN");
        assert!(zh.contains(key), "{key} missing from ZH");
    }
    // These were rendered raw (the key did not exist anywhere), so the panel
    // showed the literal text `ws.retry`.
    for key in [
        "ws.retry",
        "ws.preview.source",
        "ws.preview.noUrl",
        "ws.preview.broken",
        "ws.deliver.trimmed",
    ] {
        assert!(en.contains(key), "{key} missing from EN");
        assert!(zh.contains(key), "{key} missing from ZH");
    }
    assert!(
        app.contains("typeof vars === \"string\""),
        "t() must accept workspace.js's fallback string, or a missing key prints its own name"
    );
    assert!(
        app.contains("documentElement.setAttribute(\"lang\""),
        "the document language must follow the UI language, not stay pinned to en"
    );
}

#[test]
fn the_floating_prompt_is_single_instance_and_dismisses_on_success() {
    let html = web("index.html");
    let app = close_gui::server::app_js_source();
    let css = web("style.css");

    assert_eq!(
        html.matches("id=\"approval-float\"").count(),
        1,
        "exactly ONE prompt node — a second node is how prompts stack"
    );
    assert!(
        html.contains("class=\"approval-float hidden\""),
        "the prompt must start hidden"
    );

    // It sits above the composer and the action row is outside the scroller.
    let preview_at = html.find("id=\"approval-float-preview\"").expect("preview node");
    let actions_at = html.find("id=\"approval-float-actions\"").or_else(|| html.find("approval-float-actions")).expect("actions");
    assert!(preview_at < actions_at, "the buttons must come after the preview, never inside it");
    assert!(css.contains(".approval-float {") && css.contains("position: fixed"));
    assert!(
        css.contains(".approval-float-preview {") && css.contains("overflow: auto"),
        "only the preview may scroll; the buttons must stay visible"
    );

    let start = app.find("function showApprovalFloat(").expect("showApprovalFloat exists");
    let rest = &app[start..];
    let end = rest.find("\nfunction ").unwrap_or(rest.len());
    let body = &rest[..end];
    assert!(
        !body.contains("appendChild") && !body.contains("createElement"),
        "showApprovalFloat must REPLACE the single node, never append a new one"
    );
    assert!(body.contains("setInterval(tickApprovalFloat"), "a parked prompt must expire on its own");

    let dstart = app.find("function decideApprovalFloat(").expect("decideApprovalFloat exists");
    let drest = &app[dstart..];
    let dend = drest.find("\nfunction ").unwrap_or(drest.len());
    let dbody = &drest[..dend];
    assert!(dbody.contains("if (ok)"), "the dismiss must depend on the server confirming the decision");
    assert!(dbody.contains("hideApprovalFloat("), "a successful decision must remove the prompt");
    assert!(
        dbody.contains("invalid") && dbody.contains("approval.invalid"),
        "a 409/network failure must NOT look approved"
    );

    assert!(
        app.contains("showApprovalFloat(card.getAttribute(\"data-call\")"),
        "history replay of a pending approval must surface the prompt too"
    );
    assert!(
        app.contains("hideApprovalFloatForCall(evt.tool_call_id)"),
        "the prompt must disappear when the parked call finishes"
    );
}

/// v1.0.129 review blocker ①/③: dynamic titles are set from JS, so the
/// data-i18n sweep cannot see them. Pin the call sites — including the exact
/// "key added but never wired" bug the reviewer caught on the hanging chip.
#[test]
fn dynamic_tooltips_and_the_hanging_chip_are_localised() {
    let app = close_gui::server::app_js_source();
    let todo = web("todo-panel.js");
    for (needle, what) in [
        ("t(\"top.hangingLabel\"", "hanging chip"),
        ("t(\"img.loadFailed\"", "image retry tooltip"),
        ("t(\"attach.remove\"", "attachment remove tooltip"),
        ("t(\"session.pinned\"", "pinned tooltip"),
        ("t(\"session.running\"", "running tooltip"),
        ("t(\"session.stopOnly\"", "stop-session tooltip"),
    ] {
        assert!(app.contains(needle), "{what} is not localised: {needle}");
    }
    assert!(todo.contains("t(\"todo.fab.title\""), "todo FAB tooltip is not localised");
    assert!(todo.contains("t(\"todo.collapse\""), "todo collapse tooltip is not localised");
    for (file, text, dead) in [
        ("app.js", &app, "x.title = \"Remove\";"),
        ("app.js", &app, "pinMark.title = \"Pinned\";"),
        ("app.js", &app, "dot.title = \"running\";"),
        ("app.js", &app, "stop.title = \"Stop this session only\";"),
        ("app.js", &app, "del.title = \"Delete\";"),
        ("app.js", &app, "chip.title = \"This picture could not be loaded.\\nClick to retry."),
        ("todo-panel.js", &todo, "fab.title = \"Task list (drag anywhere on screen)\";"),
        ("todo-panel.js", &todo, "collapseBtn.title = \"Collapse to the side\";"),
    ] {
        assert!(!text.contains(dead), "{file} still sets a hardcoded English tooltip: {dead}");
    }
    assert!(
        !app.contains("+ \" hanging \" +"),
        "the hanging chip must use t(\"top.hangingLabel\")"
    );
}

/// v1.0.129 review blocker ②/④: static attributes must be wired, and a
/// data-i18n on a void/form element is a silent no-op (applyLang sets
/// textContent, and an <input> has none).
#[test]
fn static_attributes_are_wired_and_i18n_never_lands_on_a_form_control() {
    let html = web("index.html");
    // v1.0.132: the live-operations overlay (and its ops.clear key) is gone, so
    // the pin moves to another surviving static attribute of the same kind.
    for marker in [
        "data-i18n-title=\"ws.nav.reload\"",
        "data-i18n-placeholder=\"set.cap.remote.ph\"",
        "data-i18n-placeholder=\"set.cap.local.ph\"",
    ] {
        assert!(html.contains(marker), "index.html is missing {marker}");
    }
    // v3.0 R7-B: the tab strip is built by ws-tabs.js now, so the activity-dot
    // tooltips are set there. Both keys must still exist and be wired, or the
    // dots become an unlabelled colour.
    let tabs_js = web("ws-tabs.js");
    for marker in [
        "\"ws.term.activity\"",
        "\"ws.agents.activity\"",
    ] {
        assert!(tabs_js.contains(marker), "ws-tabs.js is missing the tooltip {marker}");
    }
    let mut rest = html.as_str();
    while let Some(i) = rest.find("<input") {
        let after = &rest[i..];
        let end = after.find('>').map(|e| e + 1).unwrap_or(after.len());
        let tag = &after[..end];
        assert!(
            !tag.contains("data-i18n=\""),
            "data-i18n on an <input> is a no-op; put it on a span: {tag}"
        );
        rest = &after[end..];
    }
}

