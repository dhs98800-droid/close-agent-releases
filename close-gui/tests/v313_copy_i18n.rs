//! v3.1.x / v5.3.1 -- user-facing copy honesty and dictionary guards.
//!
//! The product ships one built-in language (English) in the dictionary file
//! web/lang/en.json (schema v1, docs/i18n.md). This suite pins that:
//!   1. the shipped web UI has no hardcoded non-Latin copy outside comments,
//!      protocol sentinels and explicit guarded fallbacks;
//!   2. every dictionary key referenced by the web UI resolves in the built-in
//!      English dictionary;
//!   3. the image-generation pane is bound to the dictionary;
//!   4. the English values are present, non-empty and English (no CJK).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

fn web_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("web")
}

fn web(name: &str) -> String {
    fs::read_to_string(web_dir().join(name)).unwrap_or_else(|e| panic!("cannot read {name}: {e}"))
}

fn english_strings() -> BTreeMap<String, String> {
    let raw = web("lang/en.json");
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("lang/en.json parses");
    parsed["strings"]
        .as_object()
        .expect("strings object")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().expect("string value").to_string()))
        .collect()
}

/// True when line calls name( with a string literal first argument.
fn calls_with_string_literal(line: &str, name: &str) -> bool {
    let bytes = line.as_bytes();
    let mut from = 0;
    while let Some(rel) = line[from..].find(name) {
        let start = from + rel;
        let end = start + name.len();
        let prev_ok = start == 0 || {
            let p = bytes[start - 1] as char;
            !(p.is_ascii_alphanumeric() || p == '_' || p == '.' || p == '$')
        };
        if prev_ok {
            let rest = line[end..].trim_start();
            if let Some(after_open) = rest.strip_prefix('(') {
                if after_open.trim_start().starts_with('"') {
                    return true;
                }
            }
        }
        from = end;
    }
    false
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        (0x3400..=0x4DBF).contains(&u)
            || (0x4E00..=0x9FFF).contains(&u)
            || (0xF900..=0xFAFF).contains(&u)
            || (0xFF00..=0xFFEF).contains(&u)
    })
}

fn strip_html_comments(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find("<!--") {
        out.push_str(&rest[..at]);
        rest = &rest[at + 4..];
        match rest.find("-->") {
            Some(end) => rest = &rest[end + 3..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Every shipped JS file, minus the generated tool table.
fn shipped_js() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(web_dir())
        .expect("close-gui/web is readable")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".js") && n != "tool_text.js")
        .collect();
    names.sort();
    assert!(names.len() > 15, "suspiciously few web modules: {}", names.len());
    names
}

#[test]
fn web_ui_has_no_hardcoded_cjk_outside_comments_and_guarded_fallbacks() {
    let mut offenders: Vec<String> = Vec::new();

    // 1. index.html: after stripping comments, no CJK at all. Every visible
    //    string is bound to data-i18n* and supplied by the English dictionary.
    let html = strip_html_comments(&web("index.html"));
    for (i, line) in html.lines().enumerate() {
        if has_cjk(line) {
            offenders.push(format!("index.html:{}: {}", i + 1, line.trim()));
        }
    }

    // 2. JS modules: CJK is not allowed outside comments, protocol sentinels
    //    or an explicit guarded fallback.
    for name in shipped_js() {
        let src = web(&name);
        let mut in_block = false;
        for (idx, line) in src.lines().enumerate() {
            let lineno = idx + 1;
            let trimmed = line.trim_start();
            if in_block {
                if trimmed.contains("*/") {
                    in_block = false;
                }
                continue;
            }
            if trimmed.starts_with("/*") {
                if !trimmed.contains("*/") {
                    in_block = true;
                }
                continue;
            }
            if trimmed.starts_with("//") || trimmed.starts_with('*') {
                continue;
            }
            if calls_with_string_literal(line, "csltr") {
                offenders.push(format!("{name}:{}: forbidden non-dictionary helper csltr: {}", lineno, trimmed));
                continue;
            }
            let scrubbed = line
                .replace("[Close task finished]", "")
                .replace("[Close system notice]", "");
            if !has_cjk(&scrubbed) {
                continue;
            }
            let guarded_fallback = calls_with_string_literal(line, "tr")
                || line.contains("typeof t === \"function\"");
            if !guarded_fallback {
                offenders.push(format!("{name}:{}: {}", lineno, trimmed));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "hardcoded CJK UI copy ({}):\n{}",
        offenders.len(),
        offenders.join("\n")
    );
}

#[test]
fn every_i18n_key_used_by_web_exists_in_the_english_dictionary() {
    let en = english_strings();
    let en_keys: HashSet<String> = en.keys().cloned().collect();

    let mut missing: Vec<String> = Vec::new();
    for name in shipped_js() {
        let src = web(&name);
        for (idx, line) in src.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            let bytes = line.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                let c = bytes[i] as char;
                if !(c.is_ascii_alphabetic() || c == '_') {
                    i += 1;
                    continue;
                }
                let start = i;
                while i < bytes.len() {
                    let d = bytes[i] as char;
                    if d.is_ascii_alphanumeric() || d == '_' {
                        i += 1;
                    } else {
                        break;
                    }
                }
                let ident = &line[start..i];
                if !matches!(ident, "t" | "tt" | "label" | "uiLabel" | "tr") {
                    continue;
                }
                if start > 0 {
                    let prev = bytes[start - 1] as char;
                    if prev.is_ascii_alphanumeric() || prev == '_' || prev == '.' {
                        continue;
                    }
                }
                let rest = line[i..].trim_start();
                let Some(after_open) = rest.strip_prefix('(') else { continue };
                let after_open = after_open.trim_start();
                let Some(quoted) = after_open.strip_prefix('"') else { continue };
                let Some(endq) = quoted.find('"') else { continue };
                let key = &quoted[..endq];
                if key.is_empty() || key.ends_with('.') || key.contains("${") {
                    continue;
                }
                if !en_keys.contains(key) {
                    missing.push(format!("{name}:{}: {} -> {key}", idx + 1, ident));
                }
                i = start + ident.len();
            }
        }
    }

    let html = web("index.html");
    let mut rest = html.as_str();
    while let Some(at) = rest.find("data-i18n") {
        rest = &rest[at..];
        let Some(eq) = rest.find("=\"") else { break };
        let value = &rest[eq + 2..];
        let Some(end) = value.find('"') else { break };
        let key = &value[..end];
        if !key.is_empty() && !key.contains("${") && !en_keys.contains(key) {
            missing.push(format!("index.html: data-i18n key {key} missing from the English dictionary"));
        }
        rest = &value[end + 1..];
    }

    missing.sort();
    missing.dedup();
    assert!(
        missing.is_empty(),
        "i18n keys referenced by the web UI but absent from lang/en.json:\n{}",
        missing.join("\n")
    );
}

/// The image-generation pane must be bound to the dictionary and translate its
/// runtime status text.
#[test]
fn image_settings_are_bound_to_the_locale_dictionary() {
    let html = web("index.html");
    for attr in [
        "data-i18n=\"image.desc\"",
        "data-i18n=\"image.baseUrl\"",
        "data-i18n=\"image.model\"",
        "data-i18n-placeholder=\"image.model.ph\"",
        "data-i18n=\"image.key\"",
        "data-i18n-placeholder=\"image.key.ph\"",
        "data-i18n=\"image.size\"",
        "data-i18n=\"image.save\"",
        "data-i18n=\"image.test\"",
    ] {
        assert!(html.contains(attr), "index.html lost the binding {attr}");
    }
    let js = web("image-settings.js");
    for key in [
        "image.readFailed",
        "image.keySaved",
        "image.keyMissing",
        "image.configured",
        "image.notConfigured",
        "image.saved",
        "image.saveFailed",
        "image.saveFailedDetail",
        "image.testing",
        "image.testFailed",
        "image.testOk",
        "image.testBad",
        "image.testFailedDetail",
    ] {
        assert!(
            js.contains(&format!("t(\"{key}\"")),
            "image-settings.js must translate its status via {key}"
        );
    }
}

/// The English values are present, non-empty and English.
#[test]
fn previously_missing_english_keys_exist_and_are_english() {
    let en = english_strings();
    for key in [
        "review.empty", "review.title", "review.kind.created", "review.kind.modified",
        "review.kind.trashed", "review.loading", "review.tooLarge", "review.unreadable",
        "review.same", "review.moreLines", "ws.sidechat.timeout", "wb.agents.live",
        "wb.agents.done", "wb.agents.more", "image.desc", "chart.parseFailed",
        "ctx.pressure.compact", "failure.cancelled", "outcome.failed",
    ] {
        let value = en.get(key).unwrap_or_else(|| panic!("English dictionary missing {key}"));
        assert!(!value.is_empty(), "English value for {key} is empty");
        assert!(!has_cjk(value), "English value for {key} contains CJK: {value}");
    }
}
