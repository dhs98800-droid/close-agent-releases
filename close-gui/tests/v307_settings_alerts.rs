//! v3.0.7 — the settings pane showed ONE wall of text instead of one line.
//!
//! The user's screenshot: a Chinese conclusion and a paragraph of English
//! keychain reasons printed over each other, with the row's buttons on top of
//! the paragraph. Three separate defects produced it, and each is pinned here
//! by the expression whose absence caused it:
//!
//!  1. LAYOUT (index.html / style.css): every `.errlist` in the settings
//!     drawer was placed in grid row 2 by the same selector, so the config
//!     banner and the keychain banner occupied the SAME cell. Fixed by one
//!     container cell that stacks its children.
//!  2. CONTENT (close-core/src/config.rs): a keychain failure was written into
//!     `last_load_error` as one string joining every slot's whole English
//!     reason, and the config banner rendered that as its heading.
//!  3. RENDER (app-shell.js): the raw reason was interpolated INTO the summary
//!     sentence, so the banner could never be shorter than the reason.
//!
//! The default state the pane must show is: one line + one action, details
//! folded behind Details.

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn core_src(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .join("close-core/src")
        .join(name);
    if p.is_file() {
        return std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()));
    }
    let dir = p.with_extension("");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("rs"))
        .collect();
    files.sort();
    files
        .iter()
        .map(|f| std::fs::read_to_string(f).unwrap_or_else(|e| panic!("cannot read {}: {e}", f.display())))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The body of one `function name(...) { ... }`, line based.
fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src.find(&needle).unwrap_or_else(|| panic!("{name} not found"));
    let line_start = src[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let indent: String = src[line_start..start].chars().take_while(|c| *c == ' ').collect();
    let closer = format!("{indent}}}");
    let mut out = String::new();
    for line in src[start..].lines() {
        out.push_str(line);
        out.push('\n');
        if out.lines().count() > 1 && line == closer {
            break;
        }
    }
    out
}

/// 1. LAYOUT — the drawer has ONE cell for notices, and the banners are inside it.
#[test]
fn the_settings_drawer_stacks_its_notices_in_one_cell() {
    let html = web("index.html");
    let open = html
        .find("id=\"settings-alerts\"")
        .expect("the notices need ONE container: without it, two banners share a grid cell");
    let close = html[open..]
        .find("</div>\n      <div class=\"settings-tabs\">")
        .map(|i| open + i)
        .unwrap_or(html.len());
    let cell = &html[open..close];
    for id in ["id=\"keyring-error\"", "id=\"config-error\"", "id=\"keyring-plaintext\""] {
        assert!(cell.contains(id), "{id} must live inside the one notices cell, not beside it");
    }
    // And nothing outside it may be a banner: the drawer's other children are
    // the tab strip and the pane.
    let drawer = &html[html.find("<div class=\"drawer-scroll\">").expect("drawer")..];
    assert_eq!(
        drawer.matches("class=\"errlist hidden\"").count(),
        2,
        "the two error banners exist once each and only inside the container"
    );
}

/// 1b. LAYOUT — no selector may place a banner in the grid itself.
///
/// `#settings-drawer .drawer-scroll > .errlist { grid-row: 2 }` matched BOTH
/// banners: two blocks, one cell, text on text. That is the whole bug.
#[test]
fn no_css_rule_puts_two_banners_in_the_same_grid_cell() {
    let css = web("style.css");
    let start = css.find("#settings-drawer .drawer-scroll {").expect("the drawer grid");
    let block = &css[start..start + css[start..].find("\n}").expect("block end")];
    assert!(
        block.contains("grid-template-rows: auto minmax"),
        "two rows: notices, then the sheet: {block}"
    );
    let alerts = css
        .find("#settings-drawer .settings-alerts {")
        .expect("the container needs its own rule");
    let rule = &css[alerts..alerts + css[alerts..].find("\n}").expect("rule end")];
    assert!(
        rule.contains("flex-direction: column"),
        "the container stacks; a row would put them side by side: {rule}"
    );
    // The old rule: a child of the drawer-scroll that is a bare .errlist.
    assert!(
        !css.contains(".drawer-scroll > .errlist {"),
        "a banner placed by a grid selector is how two of them ended up in one cell"
    );
}

/// 2. CONTENT — a keychain failure no longer rides the config banner.
#[test]
fn a_keychain_failure_does_not_become_the_config_banner() {
    let cfg = core_src("config.rs");
    assert!(
        !cfg.contains("the keychain could not hand back"),
        "the joined wall sentence must not be written into last_load_error again"
    );
    assert!(
        !cfg.contains("failures.join(\"; \")"),
        "the per-slot English reasons must never be joined into one heading"
    );
    assert!(
        cfg.contains("BUDGET_MARKER"),
        "a slot the budget never reached must say so (the 0ms lie)"
    );
}

/// 3. RENDER — one line, one disclosure, raw text only inside the details.
#[test]
fn the_config_banner_is_a_line_plus_a_disclosure() {
    let js = web("app-shell.js");
    let f = js_function(&js, "renderConfigError");
    assert!(
        !f.contains("set.configError\", { detail:"),
        "the raw reason must not be interpolated into the summary: {f}"
    );
    assert!(
        f.contains("set.configError.line"),
        "the summary must be the fixed one-line conclusion: {f}"
    );
    assert!(
        f.contains("errlist-detail") && f.contains("pre.textContent = raw"),
        "the raw reason belongs in a monospace block behind Details: {f}"
    );
    assert!(
        f.contains("\"hidden\"") || f.contains("hidden\""),
        "the details start folded: the default state is one line: {f}"
    );
    // And the summary line the keychain list shows names the action.
    // The GUI ships one English dictionary; the line lives in it.
    let raw = web("lang/en.json");
    let dict: serde_json::Value = serde_json::from_str(&raw).expect("en.json parses");
    assert!(
        dict["strings"]
            .get("set.keyring.summary")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.contains("click Retry to authorize once")),
        "the one line must name the one action, not the mechanism"
    );
}

/// The bounded reader reports no deadline arithmetic.
///
/// The user's report quoted "1499ms" and then four "0ms" — the REMAINING
/// budget, not the time the OS took. The number is gone; the cause remains.
#[test]
fn the_timeout_sentence_carries_no_deadline_arithmetic() {
    let src = core_src("secrets.rs");
    assert!(
        !src.contains("timeout.as_millis()"),
        "the timeout sentence must not print a budget remainder"
    );
    assert!(
        src.contains("pub const BUDGET_MARKER"),
        "a slot that was never tried needs its own cause"
    );
}
