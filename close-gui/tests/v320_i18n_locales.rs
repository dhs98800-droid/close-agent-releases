//! v3.2 i18n gate: nine UI locales, core-slice coverage budgets, CJK guard.
//!
//! The client used to ship two dictionaries (en, zh) inside app-core.js. v3.2
//! splits the base catalogue into i18n-core.js and adds seven overlay locales
//! (ja, ko, de, fr, es, pt, ru). This suite pins the contract:
//!
//!   1. registry: manifest lists >= 8 locales; app-core's UI_LANGS, index.html
//!      script order and server EMBEDDED_ASSETS all agree with the manifest;
//!   2. coverage budgets: every locale translates 100% of the core slice, meets
//!      the overall coverage floor, and stays inside the per-file line/byte budget;
//!   3. correctness: overlay keys exist in en, carry the same {placeholder} set,
//!      are non-empty, and have no duplicates;
//!   4. CJK guard: non-CJK locales (en, de, fr, es, pt, ru) contain no CJK /
//!      kana / hangul at all; zh, ja and ko actually contain their scripts;
//!   5. runtime: the shipped locale files evaluate in boa and the language
//!      normaliser maps region tags (zh-TW, de_AT, ja-JP) to the right locale.

mod common;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate lives under repo root")
        .to_path_buf()
}

fn web(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn manifest() -> serde_json::Value {
    serde_json::from_str(include_str!("../i18n.manifest.json")).expect("i18n.manifest.json is valid JSON")
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        (0x3400..=0x4DBF).contains(&u)
            || (0x4E00..=0x9FFF).contains(&u)
            || (0xF900..=0xFAFF).contains(&u)
            || (0xFF00..=0xFFEF).contains(&u)
            || (0x3040..=0x30FF).contains(&u) // hiragana + katakana
            || (0xAC00..=0xD7AF).contains(&u) // hangul syllables
    })
}

fn extract_block<'a>(src: &'a str, start_marker: &str, end_marker: &str) -> &'a str {
    let at = src.find(start_marker).unwrap_or_else(|| panic!("missing block start {start_marker:?}"));
    let rest = &src[at + start_marker.len()..];
    let end = rest.find(end_marker).unwrap_or_else(|| panic!("missing block end {end_marker:?}"));
    &rest[..end]
}

/// Parse every `"key": "value"` pair in a locale block.
///
/// The old parser looked at one pair per line; several catalog lines carry
/// many keys (memory.* has 23 on one line), which undercounted the base
/// catalogue and let an under-floor overlay pass the coverage gate. This
/// parser walks the object literal itself (comments skipped, JS string
/// escapes decoded) so the count matches what the browser evaluates.
fn parse_js_string(s: &str, start: usize) -> (String, usize) {
    let bytes = s.as_bytes();
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let c = bytes[i + 1] as char;
            match c {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                _ => { out.push('\\'); out.push(c); }
            }
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            return (out, i + 1);
        }
        let ch = s[i..].chars().next().expect("valid char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, i)
}

fn entries(block: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = block.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() || bytes[i] == b',' {
            i += 1;
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' { i += 1; }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') { i += 1; }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] != b'"' {
            i += 1;
            continue;
        }
        let (key, next) = parse_js_string(block, i);
        i = next;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() { i += 1; }
        if i >= bytes.len() || bytes[i] != b':' { continue; }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() { i += 1; }
        if i >= bytes.len() || bytes[i] != b'"' { continue; }
        let (val, next) = parse_js_string(block, i);
        i = next;
        out.push((key, val));
    }
    out
}

fn base_dicts() -> (Vec<(String, String)>, Vec<(String, String)>) {
    let core = web("i18n-core.js");
    let en = extract_block(&core, "\n  en: {", "\n  zh: {");
    let zh = extract_block(&core, "\n  zh: {", "\n};");
    (entries(en), entries(zh))
}

fn overlay(code: &str, file: &str) -> Vec<(String, String)> {
    let src = web(file);
    let marker = format!("UI_STRINGS.{code} = {{");
    let block = extract_block(&src, &marker, "\n};");
    entries(block)
}

fn placeholders(value: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = value;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else { break };
        let name = &after[..close];
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
            out.insert(name.to_string());
        }
        rest = &after[close + 1..];
    }
    out
}

struct Locale {
    code: String,
    cjk: bool,
    complete: bool,
    file: String,
}

fn locales() -> Vec<Locale> {
    manifest()["locales"]
        .as_array()
        .expect("locales array")
        .iter()
        .map(|l| Locale {
            code: l["code"].as_str().expect("code").to_string(),
            cjk: l["cjk"].as_bool().expect("cjk"),
            complete: l["complete"].as_bool().expect("complete"),
            file: l["file"].as_str().expect("file").to_string(),
        })
        .collect()
}

#[test]
fn registry_has_at_least_eight_locales_and_every_surface_agrees() {
    let m = manifest();
    let ls = locales();
    assert!(ls.len() >= 8, "the UI must ship at least 8 locales, found {}", ls.len());
    assert_eq!(ls[0].code, "en");
    assert_eq!(m["fallback"].as_str(), Some("en"));
    let codes: Vec<&str> = ls.iter().map(|l| l.code.as_str()).collect();
    let unique: BTreeSet<&str> = codes.iter().copied().collect();
    assert_eq!(unique.len(), codes.len(), "duplicate locale codes in manifest");

    // app-core UI_LANGS must list the same codes in the same order.
    let core = web("app-core.js");
    let line = core
        .lines()
        .find(|l| l.trim_start().starts_with("const UI_LANGS = "))
        .expect("app-core.js must declare UI_LANGS");
    let array = &line[line.find('[').expect("array") + 1..line.find(']').expect("array end")];
    let declared: Vec<&str> = array.split(',').map(|s| s.trim().trim_matches('"')).filter(|s| !s.is_empty()).collect();
    assert_eq!(declared, codes, "UI_LANGS drifted from i18n.manifest.json");

    // HTML: core first, every overlay after it, all before app-core.js.
    let html = web("index.html");
    let core_tag = html.find("<script src=\"i18n-core.js\"></script>").expect("index.html loads i18n-core.js");
    let app_tag = html.find("<script src=\"app-core.js\"></script>").expect("index.html loads app-core.js");
    assert!(core_tag < app_tag, "i18n-core.js must load before app-core.js");
    for l in &ls {
        if l.file == "i18n-core.js" {
            continue;
        }
        let tag = format!("<script src=\"{}\"></script>", l.file);
        let at = html.find(&tag).unwrap_or_else(|| panic!("index.html does not load {}", l.file));
        assert!(at > core_tag && at < app_tag, "{} must load between i18n-core.js and app-core.js", l.file);
    }
    let switch_tag = html.find("<script src=\"i18n-switch.js\"></script>").expect("index.html loads i18n-switch.js");
    assert!(switch_tag > app_tag, "i18n-switch.js binds after app-core defines CloseUiLang");

    // server.rs: every overlay registered as an embedded asset + app_js_source includes the base.
    let server = include_str!("../src/server.rs");
    for l in &ls {
        if l.file != "i18n-core.js" {
            assert!(
                server.contains(&format!("path: \"/{}\"", l.file)),
                "{} is not registered in EMBEDDED_ASSETS (would 404 in the page)",
                l.file
            );
            assert!(
                server.contains(&format!("include_str!(\"../web/{}\")", l.file)),
                "{} is not embedded with include_str!",
                l.file
            );
        }
    }
    assert!(server.contains("include_str!(\"../web/i18n-core.js\")"), "app_js_source must include i18n-core.js");

    // Settings selector exposes every locale code.
    let sel = extract_block(&html, "id=\"set-ui-lang\"", "</select>");
    for code in &codes {
        assert!(sel.contains(&format!("value=\"{code}\"")), "language selector is missing option {code}");
    }

    // CJK flags match the actual locales.
    for l in &ls {
        let expected = matches!(l.code.as_str(), "zh" | "ja" | "ko");
        assert_eq!(l.cjk, expected, "manifest cjk flag wrong for {}", l.code);
    }
}

#[test]
fn every_locale_translates_the_core_slice_within_budget() {
    let m = manifest();
    let (en_vec, zh_vec) = base_dicts();
    for (name, entries) in [("en", &en_vec), ("zh", &zh_vec)] {
        let mut seen: HashMap<&str, &str> = HashMap::new();
        let mut dupes: Vec<&str> = Vec::new();
        for (k, v) in entries {
            if seen.insert(k.as_str(), v.as_str()).is_some() {
                dupes.push(k.as_str());
            }
        }
        assert!(dupes.is_empty(), "{name} dictionary has duplicate key(s): {dupes:?}");
    }
    let en: HashMap<&str, &str> = en_vec.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let zh: HashMap<&str, &str> = zh_vec.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    assert_eq!(en.len(), zh.len(), "en and zh key counts differ");
    assert!(en.len() > 1200, "base catalogue shrank unexpectedly: {}", en.len());
    for k in en.keys() {
        assert!(zh.contains_key(k), "zh missing {k}");
    }

    let core_keys: Vec<String> = m["core_keys"]
        .as_array()
        .expect("core_keys")
        .iter()
        .map(|k| k.as_str().expect("string key").to_string())
        .collect();
    assert!(core_keys.len() >= 200, "core slice looks too small: {}", core_keys.len());
    for k in &core_keys {
        assert!(en.contains_key(k.as_str()), "core key {k} is not in the en catalogue");
    }

    let budget = &m["budgets"];
    let max_lines = budget["max_locale_file_lines"].as_u64().expect("max_locale_file_lines") as usize;
    let max_bytes = budget["max_locale_file_bytes"].as_u64().expect("max_locale_file_bytes") as usize;
    let min_cov = budget["min_overall_coverage"].as_f64().expect("min_overall_coverage");

    for l in locales() {
        if l.code == "en" || l.code == "zh" {
            assert!(l.complete, "{} must be marked complete", l.code);
            continue;
        }
        let file_entries = overlay(&l.code, &l.file);
        let mut seen: HashMap<&str, &str> = HashMap::new();
        let mut dupes = Vec::new();
        for (k, v) in &file_entries {
            assert!(!v.is_empty(), "{}.{} is empty", l.code, k);
            assert!(en.contains_key(k.as_str()), "{} carries unknown key {k}", l.code);
            if seen.insert(k.as_str(), v.as_str()).is_some() {
                dupes.push(k.clone());
            }
        }
        assert!(dupes.is_empty(), "{} has duplicate keys: {dupes:?}", l.code);

        // Core slice is mandatory in every locale.
        let missing_core: Vec<&String> = core_keys.iter().filter(|k| !seen.contains_key(k.as_str())).collect();
        assert!(missing_core.is_empty(), "{} misses core-slice keys: {missing_core:?}", l.code);

        // Placeholder parity: an interpolation slot must survive translation.
        for (k, v) in &seen {
            let want = placeholders(en[k]);
            let got = placeholders(v);
            assert_eq!(got, want, "{} placeholder mismatch for {k}: en={want:?} {}={got:?}", l.code, l.code);
        }

        let coverage = seen.len() as f64 / en.len() as f64;
        assert!(
            coverage >= min_cov,
            "{} coverage {:.1}% is below the floor {:.1}%",
            l.code,
            coverage * 100.0,
            min_cov * 100.0
        );

        let src = web(&l.file);
        let lines = src.lines().count();
        assert!(lines <= max_lines, "{} is {lines} lines; locale file budget is {max_lines}", l.file);
        assert!(src.len() <= max_bytes, "{} is {} bytes; locale file budget is {max_bytes}", l.file, src.len());
    }
}

#[test]
fn cjk_guard_keeps_non_cjk_locales_clean_and_cjk_locales_real() {
    let (en_vec, zh_vec) = base_dicts();
    let en_block = web("i18n-core.js");
    let en_end = en_block.find("\n  zh: {").expect("zh block");
    let en_src = &en_block[..en_end];
    // Comments in en header mention "zh" as ASCII; the en catalogue itself must
    // carry no CJK/kana/hangul characters anywhere.
    let offenders: Vec<&str> = en_src.lines().filter(|l| has_cjk(l)).collect();
    assert!(offenders.is_empty(), "i18n-core en block leaked CJK: {offenders:?}");
    assert!(en_vec.len() > 1200);
    assert!(zh_vec.len() > 1200);

    for l in locales() {
        let src = web(&l.file);
        let block = if l.code == "en" {
            extract_block(&src, "\n  en: {", "\n  zh: {")
        } else if l.code == "zh" {
            extract_block(&src, "\n  zh: {", "\n};")
        } else {
            let marker = format!("UI_STRINGS.{} = {{", l.code);
            extract_block(&src, &marker, "\n};")
        };
        let entries_vec = entries(block);
        if l.cjk {
            let cjk_lines = entries_vec.iter().filter(|(_, v)| has_cjk(v)).count();
            assert!(
                cjk_lines >= entries_vec.len() / 2,
                "{} is marked CJK but only {cjk_lines}/{} values carry CJK script",
                l.code,
                entries_vec.len()
            );
            if l.code == "ja" {
                let kana = block.chars().any(|c| (0x3040..=0x30FF).contains(&(c as u32)));
                assert!(kana, "ja locale must contain kana, not only kanji");
            }
            if l.code == "ko" {
                let hangul = block.chars().any(|c| (0xAC00..=0xD7AF).contains(&(c as u32)));
                assert!(hangul, "ko locale must contain hangul");
            }
        } else {
            let leaks: Vec<&str> = block.lines().filter(|line| has_cjk(line)).collect();
            assert!(
                leaks.is_empty(),
                "non-CJK locale {} leaked CJK/kana/hangul into {} line(s): {:?}",
                l.code,
                leaks.len(),
                &leaks[..leaks.len().min(3)]
            );
        }
    }
}

#[test]
fn shipped_locale_files_evaluate_and_keep_the_fallback_contract() {
    let ls = locales();
    let mut script = String::new();
    script.push_str(&web("i18n-core.js"));
    script.push('\n');
    for l in &ls {
        if l.file != "i18n-core.js" {
            script.push_str(&web(&l.file));
            script.push('\n');
        }
    }
    script.push_str(
        r#"
var __counts = {};
var __need = ["en","zh","ja","ko","de","fr","es","pt","ru"];
for (var i = 0; i < __need.length; i += 1) {
  var c = __need[i];
  __counts[c] = (UI_STRINGS[c] && Object.keys(UI_STRINGS[c]).length) || 0;
}
print(JSON.stringify(__counts));
print(UI_STRINGS.de["btn.send"]);
print(UI_STRINGS.ja["settings.title"]);
print(UI_STRINGS.ko["approval.deny"]);
print(UI_STRINGS.fr["plan.title"]);
print(UI_STRINGS.es["common.retry"]);
print(UI_STRINGS.pt["btn.stop"]);
print(UI_STRINGS.ru["session.empty"]);
print(typeof UI_STRINGS.de["set.cap"]);
print(typeof UI_STRINGS.en["btn.send"]);
"#,
    );
    let out = common::eval(&script);
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines.len() >= 10, "unexpected boa output: {out}");
    let counts: BTreeMap<String, u64> = serde_json::from_str(lines[0]).expect("counts JSON");
    for l in &ls {
        let got = *counts.get(&l.code).unwrap_or(&0);
        if l.code == "en" || l.code == "zh" {
            assert!(got > 1200, "{} evaluated to only {got} keys (base dictionary broken)", l.code);
        } else {
            let want = overlay(&l.code, &l.file).len() as u64;
            assert_eq!(got, want, "{} evaluated {got} keys, parsed {want}", l.code);
        }
    }
    assert_eq!(lines[1], "Senden");
    assert_eq!(lines[2], "設定");
    assert_eq!(lines[3], "거부");
    assert_eq!(lines[4], "Avancement du plan");
    assert_eq!(lines[5], "Reintentar");
    assert_eq!(lines[6], "Parar");
    assert_eq!(lines[7], "Нет сессий");
    // An un-translated extended key stays undefined so t() falls back to English.
    assert_eq!(lines[8], "undefined");
    assert_eq!(lines[9], "string");
}

fn extract_fn(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src.find(&needle).unwrap_or_else(|| panic!("missing function {name}"));
    let rest = &src[start..];
    let brace = rest.find('{').expect("fn body");
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in rest[brace..].char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return rest[..brace + i + 1].to_string();
                }
            }
            _ => {}
        }
    }
    panic!("unterminated function {name}");
}

#[test]
fn language_normaliser_maps_region_tags_and_keeps_legacy_zh_fallback() {
    let core = web("app-core.js");
    let langs_line = core
        .lines()
        .find(|l| l.trim_start().starts_with("const UI_LANGS = "))
        .expect("UI_LANGS line");
    let normalize = extract_fn(&core, "normalizeUiLang");
    let detect = extract_fn(&core, "detectUiLang");
    let script = format!(
        r#"
var __ls = {{}};
var window = {{
  location: {{ search: __QUERY__ }},
  localStorage: {{ getItem: function () {{ return __SAVED__; }} }}
}};
var navigator = {{ languages: __NAV__, language: __NAV0__ }};
{langs_line}
{normalize}
{detect}
print(normalizeUiLang("zh-TW"));
print(normalizeUiLang("de_AT"));
print(normalizeUiLang("ja-JP"));
print(normalizeUiLang("pt-BR"));
print(normalizeUiLang("vi-VN"));
print(normalizeUiLang(""));
print(detectUiLang());
"#
    );

    let defaults = script
        .replace("__QUERY__", r#""""#)
        .replace("__SAVED__", r#""""#)
        .replace("__NAV__", r#"["ja-JP", "en-US"]"#)
        .replace("__NAV0__", r#""ja-JP""#);
    let out = common::eval(&defaults);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines, ["zh", "de", "ja", "pt", "en", "en", "ja"], "normaliser output: {out}");

    // Explicit ?lang= overrides the browser preference; saved localStorage wins over browser.
    let query = script
        .replace("__QUERY__", r#""?lang=fr""#)
        .replace("__SAVED__", r#""""#)
        .replace("__NAV__", r#"["de-DE"]"#)
        .replace("__NAV0__", r#""de-DE""#);
    assert_eq!(common::eval(&query).lines().last(), Some("fr"));
    let saved = script
        .replace("__QUERY__", r#""""#)
        .replace("__SAVED__", r#""ko""#)
        .replace("__NAV__", r#"["de-DE"]"#)
        .replace("__NAV0__", r#""de-DE""#);
    assert_eq!(common::eval(&saved).lines().last(), Some("ko"));
}
