//! v1.0.133 CSS cascade contracts.
//!
//! A reviewer found two cascade regressions that no DOM behaviour test can see:
//!   * dark mode is now removed entirely, and boot is hard-locked to light;
//!   * the legacy html.macos #send-btn outline rule outranked the plain
//!     #send-btn fill, leaving accent text on a transparent/accent surface.
//! The remaining checks pin the send key block and the one-surface composer.
//!
//! These tests pin the selector ORDER and the declarations that make the
//! winning rules win. They are not a substitute for the real dark screenshot;
//! they fail if a future edit deletes or re-orders the override.

use std::path::PathBuf;

fn css() -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join("style.css");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// v4.0.0 QA (F3): the light-only lock was replaced by a real appearance
/// control. The base default stays light (the v1.0.133 guard block remains), and
/// a dark theme is painted by one token/component override under
/// html[data-theme="dark"]; "auto" follows the OS through prefers-color-scheme.
#[test]
fn theme_supports_light_dark_and_system_follow() {
    let css = css();
    assert!(
        css.contains("v1.0.133: light-only guard"),
        "the light default guard must stay in the stylesheet"
    );
    let dark_at = css
        .find("v4.0.0 QA (F3) — dark theme")
        .expect("the dark theme block is missing");
    let dark = &css[dark_at..];
    assert!(
        dark.contains("html[data-theme=\"dark\"] {"),
        "dark theme must be selected by html[data-theme=\"dark\"]"
    );
    for token in [
        "--ink:", "--secondary:", "--muted:", "--paper:", "--paper-raised:", "--tint:",
        "--edge:", "--line:", "--accent:", "--accent-tint:", "--glass-bg:",
    ] {
        assert!(dark.contains(token), "the dark token block is missing {token}");
    }
    assert!(
        dark.contains("color-scheme: dark;"),
        "dark theme must declare color-scheme: dark"
    );
    // The surfaces named by the QA report must really be covered, not just the
    // root variables: topbar, sidebar, settings, palette, drawers, tool cards,
    // inputs and scrollbars all have a dark rule.
    for needle in [
        "#topbar",
        "#session-drawer",
        "#settings-drawer",
        "#settings-drawer .settings-card",
        ".palette-panel",
        ".palette-overlay",
        ".drawer",
        ".tool-card",
        "input[type=text]",
        "textarea",
        "::-webkit-scrollbar-thumb",
        ".composer-inner",
        ".bubble.user",
        ".bubble.assistant",
        "#automation-panel",
    ] {
        assert!(
            dark.contains(needle),
            "the dark block does not cover {needle}"
        );
    }

    let app = close_gui::server::app_js_source();
    assert!(
        app.contains("function normalizeTheme(raw)"),
        "normalizeTheme must accept the saved preference"
    );
    assert!(
        app.contains("function resolveTheme(pref)"),
        "resolveTheme must resolve auto through the OS"
    );
    assert!(
        app.contains("(prefers-color-scheme: dark)"),
        "auto theme must read prefers-color-scheme"
    );
    assert!(
        app.contains("applyThemeValue(CURRENT_THEME)"),
        "boot must honour the persisted theme preference"
    );
    assert!(
        app.contains("function persistThemePreference(pref)"),
        "changing the theme must persist to settings"
    );
    assert!(
        app.contains("/api/settings") && app.contains("theme: next"),
        "theme preference must be persisted through /api/settings"
    );
}

#[test]
fn the_final_send_block_outranks_the_legacy_macos_outline_rule() {
    let css = css();
    let last = css
        .rfind("#send-btn,\nhtml.macos #send-btn {")
        .expect("the final send override block is missing");
    // Search only BEFORE the final block: its own second line also matches the
    // legacy selector, and rfind over the whole file would point at itself.
    let legacy = css[..last]
        .rfind("html.macos #send-btn {")
        .expect("the legacy macOS send rule is missing");
    assert!(
        last > legacy,
        "the final #send-btn, html.macos #send-btn block must come after the legacy outline rule"
    );
    let block = &css[last..css.len().min(last + 900)];
    for needle in [
        "border-radius: var(--r-card);",
        "border: 0;",
        "background: var(--accent);",
        "color: var(--paper);",
    ] {
        assert!(block.contains(needle), "send override is missing {needle}: {block}");
    }
}

#[test]
fn the_composer_is_one_centred_surface() {
    let css = css();
    let marker = css
        .find("v1.0.133: the last one-offs")
        .expect("the v1.0.133 UI block is missing");
    let tail = &css[marker..];
    assert!(
        tail.contains("align-items: center;"),
        "the composer row must centre every control on one line"
    );
    let input = tail.find("#task-input {").expect("#task-input override is missing");
    let block = &tail[input..tail.len().min(input + 300)];
    for needle in [
        "background: transparent;",
        "border-color: transparent;",
        "box-shadow: none;",
        "padding: var(--s11) var(--s4);",
    ] {
        assert!(
            block.contains(needle),
            "the single-surface input is missing {needle}: {block}"
        );
    }
}

// v4.0.1 — UI polish contract: the version metadata stays in flow, errors are
// dismissible and never cover approval, and inline-CSS panels follow tokens.
fn web_js(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

#[test]
fn v401_metadata_toast_and_inline_panels_follow_shared_tokens() {
    let css = css();
    let dark_at = css.find("v4.0.0 QA (F3) — dark theme").expect("dark block");
    let dark = &css[dark_at..];

    // Version metadata is an in-flow sidebar caption, not a fixed dark pill.
    assert!(css.contains(".app-meta {"), "missing .app-meta sidebar metadata rule");
    assert!(css.contains(".sidebar-foot-actions"), "sidebar footer needs the action row");
    assert!(css.contains("font-family: var(--mono);"), "metadata uses the mono token");
    let standalone = web_js("web-standalone.js");
    assert!(!standalone.contains("position:fixed"), "metadata must not be a fixed overlay");
    assert!(!standalone.contains("rgba(17,24,39"), "metadata must not carry a hard-coded dark fill");
    assert!(standalone.contains("app-meta"), "metadata uses the shared class");
    let html = web_js("index.html");
    assert!(html.contains("id=\"close-web-badge\" class=\"app-meta\""), "index must provide the footer slot");
    assert!(html.contains("sidebar-foot-actions"), "index must keep the two footer buttons in their row");

    // Error toast: visible close control, auto-dismiss deadline, lifted from approvals.
    assert!(css.contains(".toast-close"), "toast needs a visible dismiss control");
    assert!(css.contains("body.has-approval #toast"), "toast must leave the approval area while a card is open");
    assert!(css.contains("max-width: min(340px, calc(100vw - 2 * var(--s20)))"), "toast must not overflow a narrow window");
    assert!(html.contains("id=\"toast-close\""), "index must render the toast close button");
    assert!(html.contains("id=\"toast-msg\""), "toast text lives in its own span so the close button survives");
    let core = web_js("app-core.js");
    assert!(core.contains("const ERROR_TOAST_MS = 6000;"), "showError must arm a finite deadline");
    assert!(core.contains("showToast(msg, ERROR_TOAST_MS, true)"), "showError must use the deadline");
    // v5.3.1: the approval prompt subsystem lives in its own slice.
    let approval = web_js("approval_float.js");
    assert!(approval.contains("classList.add(\"has-approval\")"), "approval show must mark the body");
    assert!(approval.contains("classList.remove(\"has-approval\")"), "approval hide must clear the marker");
    assert!(css.contains("status-text[data-status=\"failed\"]"), "failed pill has its own tone");

    // Content viewer is painted by classes/tokens, with dark coverage for the
    // workspace panels that still carry literal light colours.
    assert!(css.contains("#content-viewer .content-viewer-box"), "diff viewer uses class styling");
    assert!(css.contains("background: var(--paper);") && css.contains("border-radius: var(--r-sheet);"));
    for needle in [
        "html[data-theme=\"dark\"] .cv-card",
        "html[data-theme=\"dark\"] .sc-input",
        "html[data-theme=\"dark\"] .ws-head",
        "html[data-theme=\"dark\"] #automation-panel .auto-btn.primary",
    ] {
        assert!(dark.contains(needle), "dark block missing {needle}");
    }

    // Inline-styled panels resolve colours/radii from the shared tokens and
    // never fall back to their old dark-only palette.
    let token_cases: Vec<(&str, Vec<&str>)> = vec![
        ("extensions-panel.js", vec!["var(--paper)", "var(--ink)", "var(--r-card)", "var(--r-ctl)"]),
        ("mcp-panel.js", vec!["var(--paper)", "var(--ink)", "var(--r-card)", "var(--r-ctl)"]),
        ("automation.js", vec!["var(--paper)", "var(--ink)", "var(--r-card)", "var(--r-ctl)"]),
        ("todo-panel.js", vec!["var(--paper-raised)", "var(--ink)", "var(--accent)", "var(--r-card)"]),
        ("loop-status.js", vec!["var(--paper-raised)", "var(--muted)", "var(--r-pill)", "body.has-approval #loop-status"]),
        ("session-log.js", vec!["var(--r-sheet)", "var(--r-card)", "var(--r-ctl)"]),
    ];
    for (name, tokens) in token_cases {
        let src = web_js(name);
        for token in tokens {
            assert!(src.contains(token), "{name} must use {token}");
        }
    }
    let stale_cases: Vec<(&str, Vec<&str>)> = vec![
        ("extensions-panel.js", vec!["#17181c", "#1d1f25", "#2c2e36", "#343744"]),
        ("mcp-panel.js", vec!["#17181c", "#1d1f25", "#2c2e36", "#343744"]),
        ("automation.js", vec!["#5b5ce2", "rgba(255,255,255,.5)", "var(--bg, #fbfbfd)"]),
        ("todo-panel.js", vec!["#6366f1", "rgba(250,250,252", "#2e9e5b", "rgba(20,20,30"]),
        ("loop-status.js", vec!["rgba(28,28,32", "#3ea6ff", "#f5a623", "#5ac878"]),
        ("services-panel.js", vec!["#c0392b", "var(--border,#ddd)", "var(--border,#eee)"]),
    ];
    for (name, stale) in stale_cases {
        let src = web_js(name);
        for bad in stale {
            assert!(!src.contains(bad), "{name} still carries the old hard-coded value {bad}");
        }
    }
    let sessions = web_js("app-sessions.js");
    assert!(!sessions.contains("background:#fff;border:1px solid #e8e8e8"), "content viewer must not hard-code a white card");
    assert!(sessions.contains("content-viewer-box"), "content viewer uses its class");
}
