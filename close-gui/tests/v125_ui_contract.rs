//! v1.0.125 frontend contract tests.
//!
//! Three invariants that the delete-the-confirmation-channel work must not
//! break, all checkable without a browser:
//!
//! 1. `UI_STRINGS.en` and `UI_STRINGS.zh` carry EXACTLY the same key set
//!    (v1.0.126 closed the 1.0.124 debt), and the `en` block contains no CJK.
//! 2. Every DOM id `app.js` looks up still exists in `index.html` (or is created
//!    by `app.js` itself). Deleting the confirm/override dialogs removed a whole
//!    corner card — this is the "zero dead references" check (§3 item 12).
//! 3. The deleted HTTP endpoints do not come back through the frontend.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

fn web(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Split `UI_STRINGS` into its `en` and `zh` source blocks.
fn locale_blocks(js: &str) -> (&str, &str) {
    let en_at = js.find("\n  en: {").expect("UI_STRINGS.en exists");
    let zh_at = js.find("\n  zh: {").expect("UI_STRINGS.zh exists");
    assert!(en_at < zh_at, "en must come before zh");
    let after_zh = &js[zh_at..];
    let end = after_zh.find("\n};").unwrap_or(after_zh.len());
    (&js[en_at..zh_at], &after_zh[..end])
}

/// Every `"key": ` line of a locale block.
fn keys_in(block: &str) -> Vec<String> {
    block
        .lines()
        .filter_map(|line| {
            let t = line.trim_start();
            let rest = t.strip_prefix('"')?;
            let (key, _) = rest.split_once("\": ")?;
            Some(key.to_string())
        })
        .collect()
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        (0x3400..=0x4DBF).contains(&u) // CJK ext A
            || (0x4E00..=0x9FFF).contains(&u) // CJK unified
            || (0xF900..=0xFAFF).contains(&u) // compatibility
            || (0xFF00..=0xFFEF).contains(&u) // full-width forms
    })
}

/// v1.0.126: the 1.0.124 debt is paid. Both dictionaries must carry EXACTLY the
/// same key set — no missing translation, no orphan, no exception file. The four
/// pre-existing duplicate keys in `en` are the only allowed collision (their
/// runtime meaning is still dynamic), and `zh` must stay duplicate-free.
#[test]
fn en_and_zh_key_sets_are_strictly_equal() {
    let js = close_gui::server::app_js_source();
    let (en, zh) = locale_blocks(&js);
    let en_keys = keys_in(en);
    let zh_keys = keys_in(zh);
    let en_set: HashSet<&String> = en_keys.iter().collect();
    let zh_set: HashSet<&String> = zh_keys.iter().collect();

    // 1. No orphan translation.
    let mut missing_in_en: Vec<&&String> = zh_set.difference(&en_set).collect();
    missing_in_en.sort();
    assert!(
        missing_in_en.is_empty(),
        "zh keys with no en string: {missing_in_en:?}"
    );

    // 2. Every English string has a Chinese one. "Add a key without a
    // translation" is now a test failure, not a debt entry.
    let mut missing_in_zh: Vec<&&String> = en_set.difference(&zh_set).collect();
    missing_in_zh.sort();
    assert!(
        missing_in_zh.is_empty(),
        "en strings with no zh translation: {missing_in_zh:?}"
    );

    // 3. Duplicates would silently shadow each other. v4.0.0 renamed the HTTP
    // wire keys to `wireApi.*` and removed the duplicate `vendor.writer`, so
    // the pre-existing 1.0.124 collisions are gone: no duplicate is allowed.
    let mut dupes: Vec<String> = {
        let mut counts: std::collections::HashMap<&String, usize> =
            std::collections::HashMap::new();
        for k in &en_keys {
            *counts.entry(k).or_insert(0) += 1;
        }
        counts
            .into_iter()
            .filter(|(_, n)| *n > 1)
            .map(|(k, _)| k.clone())
            .collect()
    };
    dupes.sort();
    assert!(
        dupes.is_empty(),
        "duplicate key(s) in the en block: {dupes:?}"
    );
    assert_eq!(zh_keys.len(), zh_set.len(), "duplicate key in zh block");

    // A dictionary of one-word brand names would pass parity while being
    // untranslated. Sample the strings the user sees first.
    for key in ["chat.title", "settings.title", "approval.awaiting", "set.save"] {
        let line = zh
            .lines()
            .find(|l| l.trim_start().starts_with(&format!("\"{key}\":")))
            .unwrap_or_else(|| panic!("{key} missing from zh"));
        assert!(
            has_cjk(line),
            "the zh translation of {key} must be Chinese, got {line:?}"
        );
    }

    assert!(en_keys.len() > 500, "suspiciously few strings: {}", en_keys.len());
}

#[test]
fn the_en_block_contains_no_cjk() {
    let js = close_gui::server::app_js_source();
    let (en, _) = locale_blocks(&js);
    let offenders: Vec<&str> = en
        .lines()
        .filter(|l| has_cjk(l))
        .map(|l| l.trim())
        .collect();
    assert!(
        offenders.is_empty(),
        "the en block must carry no CJK (found {}): {offenders:#?}",
        offenders.len()
    );
}

#[test]
fn every_data_i18n_key_in_the_html_exists() {
    let js = close_gui::server::app_js_source();
    let (en, _) = locale_blocks(&js);
    let keys: HashSet<String> = keys_in(en).into_iter().collect();
    let html = web("index.html");
    let mut missing = Vec::new();
    let mut rest = html.as_str();
    while let Some(at) = rest.find("data-i18n=") {
        rest = &rest[at + "data-i18n=".len()..];
        let Some(q) = rest.chars().next() else { break };
        if q != '"' {
            continue;
        }
        let body = &rest[1..];
        let Some(end) = body.find('"') else { break };
        let key = &body[..end];
        if !key.is_empty() && !key.contains("${") && !keys.contains(key) {
            missing.push(key.to_string());
        }
        rest = &body[end + 1..];
    }
    missing.sort();
    missing.dedup();
    assert!(
        missing.is_empty(),
        "data-i18n keys with no string: {missing:?}"
    );
}

/// `getElementById("x")` calls in app.js whose id exists neither in index.html
/// nor as an element app.js creates at runtime.
#[test]
fn app_js_has_no_orphan_element_lookups() {
    let js = close_gui::server::app_js_source();
    let html = web("index.html");

    let mut html_ids: HashSet<String> = HashSet::new();
    let mut rest = html.as_str();
    while let Some(at) = rest.find("id=\"") {
        rest = &rest[at + 4..];
        let Some(end) = rest.find('"') else { break };
        html_ids.insert(rest[..end].to_string());
        rest = &rest[end + 1..];
    }

    // Elements created by app.js itself: `.id = "x"`, `id="x"` in a template, or
    // `createElement` + assignment. Collect the literal assignments.
    let mut created: HashSet<String> = HashSet::new();
    for pat in [".id = \"", "id=\"", "id = \""] {
        let mut r = js.as_str();
        while let Some(at) = r.find(pat) {
            r = &r[at + pat.len()..];
            let Some(end) = r.find('"') else { break };
            let id = &r[..end];
            if !id.is_empty() && !id.contains(' ') && !id.contains('+') {
                created.insert(id.to_string());
            }
            r = &r[end + 1..];
        }
    }

    let mut lookups: Vec<String> = Vec::new();
    let mut r = js.as_str();
    while let Some(at) = r.find("getElementById(\"") {
        r = &r[at + "getElementById(\"".len()..];
        let Some(end) = r.find('"') else { break };
        lookups.push(r[..end].to_string());
        r = &r[end + 1..];
    }
    assert!(!lookups.is_empty(), "no getElementById calls found — parser drift?");

    let mut orphans: Vec<String> = lookups
        .into_iter()
        .filter(|id| !html_ids.contains(id) && !created.contains(id))
        .collect();
    orphans.sort();
    orphans.dedup();
    assert!(
        orphans.is_empty(),
        "app.js looks up ids that no element provides: {orphans:?}"
    );
}

#[test]
fn the_deleted_confirmation_channel_leaves_no_frontend_trace() {
    let js = close_gui::server::app_js_source();
    for dead in [
        "/api/confirm",
        "/api/override",
        "confirm_requested",
        "waiting_confirm",
        "waiting_override",
        "blocked_id",
        "overridable",
    ] {
        assert!(
            !js.contains(dead),
            "the deleted confirmation channel still appears in app.js: {dead}"
        );
    }
    // ask_user is NOT deleted — the answer is a tool return value.
    assert!(js.contains("/api/ask"), "the ask_user channel must stay");
    let html = web("index.html");
    assert!(
        !html.contains("corner-card"),
        "the corner card markup must be gone"
    );
}
