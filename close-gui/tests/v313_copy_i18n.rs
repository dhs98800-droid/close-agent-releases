//! v3.1.x — user-facing copy honesty and i18n guards (G05/G13 copy part).
//!
//! Two things the product used to get wrong and that nothing could fail on:
//!   1. English UI still rendered hardcoded Chinese (the image-generation pane
//!      had no i18n binding at all; several UI_STRINGS keys referenced by the
//!      review / side-chat / workbench modules were missing, so `t(key, "中文")`
//!      fell back to Chinese even in an English locale);
//!   2. the source could grow new hardcoded CJK copy without any gate noticing.
//!
//! The scan below is deliberately strict: a CJK literal is allowed ONLY inside
//! `UI_STRINGS.zh` (the dictionary itself), inside a JS comment, as a backend
//! protocol sentinel (`[Close 任务完成]` / `[Close 系统通知]`), or on a line that
//! is an explicit no-dictionary fallback (`tr("key", …, "中文")` or an
//! `typeof t === "function" ? t(...) : "中文"` ternary). Every keyed call must
//! resolve in BOTH dictionaries, so an English locale can never fall back to a
//! Chinese default argument.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

fn web_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("web")
}

fn web(name: &str) -> String {
    fs::read_to_string(web_dir().join(name)).unwrap_or_else(|e| panic!("cannot read {name}: {e}"))
}

/// True when `line` calls `name(` with a string literal first argument.
///
/// Identifier-boundary aware: `csltr("` contains the substring `tr("`, but it is
/// a different function, and that substring match is exactly how 49 hardcoded
/// CJK lines in session-log.js slipped past this guard before v4.0.0.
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

/// Line range of `UI_STRINGS.zh` inside app-core.js (1-based, inclusive).
fn zh_block_range(js: &str) -> (usize, usize) {
    let zh_at = js.find("\n  zh: {").expect("UI_STRINGS.zh exists");
    let start = js[..zh_at].matches('\n').count() + 2;
    let tail = &js[zh_at..];
    let end_rel = tail.find("\n};").expect("UI_STRINGS closes");
    let end = start + tail[..end_rel].matches('\n').count();
    (start, end)
}

fn locale_keys(js: &str) -> (HashSet<String>, HashSet<String>) {
    let en_at = js.find("\n  en: {").expect("UI_STRINGS.en exists");
    let zh_at = js.find("\n  zh: {").expect("UI_STRINGS.zh exists");
    let zh_end = zh_at + js[zh_at..].find("\n};").expect("UI_STRINGS.zh closes");
    let keys = |block: &str| -> HashSet<String> {
        block
            .lines()
            .filter_map(|line| {
                let t = line.trim_start();
                let rest = t.strip_prefix('"')?;
                let (key, _) = rest.split_once("\": ")?;
                Some(key.to_string())
            })
            .collect()
    };
    (keys(&js[en_at..zh_at]), keys(&js[zh_at..zh_end]))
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

/// Every tracked JS file we ship, minus the generated table (its zh block is
/// checked by the CLI=GUI tool-row contract instead).
fn shipped_js() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(web_dir())
        .expect("close-gui/web is readable")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().rsplit('/').next().unwrap_or("").to_string())
        .filter(|n| n.ends_with(".js") && n != "tool_text.js" && n != "i18n-core.js" && !n.starts_with("i18n-"))
        .collect();
    names.sort();
    assert!(names.len() > 15, "suspiciously few web modules: {}", names.len());
    names
}

#[test]
fn web_ui_has_no_hardcoded_cjk_outside_locale_and_guarded_fallbacks() {
    let mut offenders: Vec<String> = Vec::new();

    // 1. index.html: after stripping comments, no CJK at all. Every visible
    //    string is bound to data-i18n* and supplied by both dictionaries.
    let html = strip_html_comments(&web("index.html"));
    for (i, line) in html.lines().enumerate() {
        if has_cjk(line) {
            offenders.push(format!("index.html:{}: {}", i + 1, line.trim()));
        }
    }

    // 2. JS modules: CJK is only allowed in UI_STRINGS.zh, comments, protocol
    //    sentinels, or an explicit guarded fallback.
    let core = web("i18n-core.js");
    let (zh_start, zh_end) = zh_block_range(&core);
    for name in shipped_js() {
        let src = web(&name);
        let mut in_block = false;
        for (idx, line) in src.lines().enumerate() {
            let lineno = idx + 1;
            if name == "app-core.js" && (zh_start..=zh_end).contains(&lineno) {
                continue;
            }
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
            // v4.0.0: `csltr(` (the old ad-hoc zh/en helper) is not a
            // dictionary lookup and must never come back. Check it on every
            // shipped module, CJK or not.
            if calls_with_string_literal(line, "csltr") {
                offenders.push(format!("{name}:{}: forbidden non-dictionary helper csltr: {}", lineno, trimmed));
                continue;
            }
            let scrubbed = line
                .replace("[Close task finished]", "")
                .replace("[Close system notice]", "")
                .replace("[Close 任务完成]", "")
                .replace("[Close 系统通知]", "");
            if !has_cjk(&scrubbed) {
                continue;
            }
            // Only an explicit `tr("key", ..., "中文")` fallback may carry CJK.
            // The old `line.contains("tr(\"")` also matched `csltr("...` and
            // `...str("...`, so it waived every CJK line that contained `tr("`.
            let guarded_fallback = calls_with_string_literal(line, "tr")
                || line.contains("typeof t === \"function\"");
            if !guarded_fallback {
                offenders.push(format!("{name}:{}: {}", lineno, trimmed));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "hardcoded CJK UI copy outside UI_STRINGS/guarded fallbacks ({}):\n{}",
        offenders.len(),
        offenders.join("\n")
    );
}

#[test]
fn every_i18n_key_used_by_web_exists_in_both_dictionaries() {
    let core = web("i18n-core.js");
    let (en, zh) = locale_keys(&core);
    assert_eq!(en, zh, "en and zh dictionaries must carry the same key set");

    let mut missing: Vec<String> = Vec::new();
    for name in shipped_js() {
        let src = web(&name);
        for (idx, line) in src.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            // t("key") / tt("key", …) / label("key", …) / uiLabel("key", …) / tr("key", …)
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
                if !en.contains(key) || !zh.contains(key) {
                    missing.push(format!("{name}:{}: {} -> {key}", idx + 1, ident));
                }
                i = start + ident.len();
            }
        }
    }

    // data-i18n / data-i18n-title / data-i18n-placeholder / data-i18n-aria-label
    let html = web("index.html");
    let mut rest = html.as_str();
    while let Some(at) = rest.find("data-i18n") {
        rest = &rest[at..];
        // skip the attribute name up to the opening quote
        let Some(eq) = rest.find("=\"") else { break };
        let value = &rest[eq + 2..];
        let Some(end) = value.find('"') else { break };
        let key = &value[..end];
        if !key.is_empty() && !key.contains("${") && (!en.contains(key) || !zh.contains(key)) {
            missing.push(format!("index.html: data-i18n key {key} missing from a dictionary"));
        }
        rest = &value[end + 1..];
    }

    missing.sort();
    missing.dedup();
    assert!(
        missing.is_empty(),
        "i18n keys referenced by the web UI but absent from en/zh:\n{}",
        missing.join("\n")
    );
}

/// The image-generation pane was the loudest English-UI leak: the whole HTML
/// block had no data-i18n binding and image-settings.js wrote Chinese status
/// text directly. Pin the bindings and the runtime translator calls.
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

/// The English dictionary must actually translate the keys whose absence used
/// to make English users see Chinese fallback arguments.
#[test]
fn previously_missing_english_keys_exist_and_are_english() {
    let js = web("i18n-core.js");
    let en_at = js.find("\n  en: {").expect("en block");
    let zh_at = js.find("\n  zh: {").expect("zh block");
    let en_block = &js[en_at..zh_at];
    for key in [
        "review.empty", "review.title", "review.kind.created", "review.kind.modified",
        "review.kind.trashed", "review.loading", "review.tooLarge", "review.unreadable",
        "review.same", "review.moreLines", "ws.sidechat.timeout", "wb.agents.live",
        "wb.agents.done", "wb.agents.more", "image.desc", "chart.parseFailed",
        "ctx.pressure.compact", "failure.cancelled", "outcome.failed",
    ] {
        let needle = format!("\"{key}\": \"");
        let at = en_block.find(&needle).unwrap_or_else(|| panic!("en missing {key}"));
        let rest = &en_block[at + needle.len()..];
        let end = rest.find("\",\n").or_else(|| rest.find("\"\n")).unwrap_or(rest.len());
        let value = &rest[..end];
        assert!(!value.is_empty(), "en value for {key} is empty");
        assert!(!has_cjk(value), "en value for {key} contains CJK: {value}");
    }
}
