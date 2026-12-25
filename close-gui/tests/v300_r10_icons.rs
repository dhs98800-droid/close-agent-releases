//! v3.0 R10-A1: every icon the UI asks for exists in the sprite.
//!
//! The defect: `ws-tabs.js` names `i-globe`, `i-panel` and `i-cpu` for the
//! six workbench entries, and `icons.svg` had none of the three. Nothing
//! failed — `<use href="#i-globe">` on a missing symbol renders NOTHING, so the
//! browser entry in the empty state was a blank square that no test, log or
//! error mentioned. The same class of bug was already in the shipped page:
//! `i-image` and `i-terminal` were referenced from JS and defined only in
//! `icons.svg`, while the page renders from its INLINE sprite — also blank.
//!
//! So this suite asserts the invariant, not the three names:
//!
//!   1. every icon id the page and the scripts name (literal `href`, a table
//!      entry such as `CloseTabs.KINDS`, or a concatenated fragment) exists in
//!      `icons.svg`;
//!   2. the page's inline sprite and `icons.svg` are the SAME set — either file
//!      drifting produces a silently blank icon in one of the two renderers;
//!   3. the three entries added by R10-A1 keep the artwork contract (24×24,
//!      1.5px stroke, `currentColor`).

mod common;

use std::collections::BTreeSet;
use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// The `<symbol id="…">` ids in one blob of SVG.
fn symbol_ids(svg: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = svg;
    while let Some(i) = rest.find("<symbol id=\"") {
        let after = &rest[i + "<symbol id=\"".len()..];
        if let Some(end) = after.find('"') {
            out.insert(after[..end].to_string());
            rest = &after[end..];
        } else {
            break;
        }
    }
    out
}

/// The page's inline sprite (the one the browser actually renders with).
fn inline_sprite() -> String {
    let html = web("index.html");
    let start = html
        .find("<svg xmlns=\"http://www.w3.org/2000/svg\" style=\"display:none\">")
        .expect("the page must carry its inline icon sprite");
    let after = &html[start..];
    let end = after.find("</svg>").expect("the inline sprite must be closed") + "</svg>".len();
    after[..end].to_string()
}

fn is_id(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Every icon id the page and the shipped scripts name.
///
/// Three shapes, because the frontend builds icons three ways:
///   * `<use href="#i-x"/>` — a literal;
///   * `icon: "i-x"` in a table (KINDS, the sidebar entries);
///   * `'<use href="#i-' + (c ? "image" : "paperclip")` — a fragment
///     concatenated with a ternary; the literal branches are the ids.
fn icon_refs() -> BTreeSet<String> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web");
    let mut files: Vec<PathBuf> = vec![dir.join("index.html")];
    for entry in std::fs::read_dir(&dir).expect("web dir") {
        let p = entry.expect("dir entry").path();
        if p.extension().and_then(|e| e.to_str()) == Some("js") {
            files.push(p);
        }
    }
    let mut out = BTreeSet::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap_or_default();
        // href="#i-x"
        let mut rest = text.as_str();
        while let Some(i) = rest.find("href=\"#") {
            let after = &rest[i + "href=\"#".len()..];
            match after.find('"') {
                Some(end) => {
                    let id = &after[..end];
                    if is_id(id) {
                        out.insert(id.to_string());
                    }
                    rest = &after[end..];
                }
                None => break,
            }
        }
        // A file that defines its own glyph table (\`"i-x": '<path …>'\`) owns
        // those ids: tool_card.js draws tool icons itself instead of <use>.
        let mut local: BTreeSet<String> = BTreeSet::new();
        {
            let mut rest = text.as_str();
            while let Some(i) = rest.find("\"i-") {
                let after = &rest[i + 3..];
                let Some(end) = after.find('"') else { break };
                let id = format!("i-{}", &after[..end]);
                let is_key = after[end + 1..].trim_start().starts_with(':');
                if is_key && is_id(&id) {
                    local.insert(id);
                }
                rest = &after[end..];
            }
        }
        // "i-x" literals (the KINDS / sidebar tables).
        for quote in ['"', '\''] {
            let needle = format!("{quote}i-");
            let mut rest = text.as_str();
            while let Some(i) = rest.find(&needle) {
                let after = &rest[i + needle.len()..];
                let end = after.find(quote).unwrap_or(after.len());
                let id = format!("i-{}", &after[..end]);
                if is_id(&id) && !local.contains(&id) {
                    out.insert(id);
                }
                rest = &after[end..];
            }
        }
        // The ternary branches of a `href="#i-' + …` concatenation.
        for line in text.lines() {
            if !line.contains("href=\"#i-'") {
                continue;
            }
            let bytes = line.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    if let Some(end) = line[i + 1..].find('"') {
                        let id = format!("i-{}", &line[i + 1..i + 1 + end]);
                        if is_id(&id) {
                            out.insert(id);
                        }
                        i = i + 1 + end;
                    } else {
                        break;
                    }
                }
                i += 1;
            }
        }
    }
    out
}

/// The icon ids the tab model itself names, read from the real module rather
/// than from a copy of the table in this test.
fn kinds_icons() -> BTreeSet<String> {
    let dom = web("tests/dom.js");
    let tabs = web("ws-tabs.js");
    let script = format!(
        "var self = {{}};\n{dom}\n{tabs}\nself.CloseTabs.KINDS.forEach(function (k) {{ print(k.icon); }});\n"
    );
    common::eval(&script)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

#[test]
fn every_icon_the_ui_references_exists_in_icons_svg() {
    let sprite = symbol_ids(&web("icons.svg"));
    assert!(!sprite.is_empty(), "icons.svg must define at least one symbol");

    let mut wanted = icon_refs();
    wanted.extend(kinds_icons());
    let missing: Vec<&String> = wanted.iter().filter(|id| !sprite.contains(*id)).collect();
    assert!(
        missing.is_empty(),
        "these icon ids are named by the UI but absent from web/icons.svg, so they render BLANK \
         with no error: {missing:?}\n\
         define them in icons.svg AND in the page's inline sprite"
    );
}

#[test]
fn the_page_sprite_and_icons_svg_define_the_same_set() {
    let on_disk = symbol_ids(&web("icons.svg"));
    let inline = symbol_ids(&inline_sprite());
    let only_file: Vec<&String> = on_disk.difference(&inline).collect();
    let only_page: Vec<&String> = inline.difference(&on_disk).collect();
    assert!(
        only_file.is_empty() && only_page.is_empty(),
        "the two sprites drifted: only in icons.svg {only_file:?}, only in the page {only_page:?}. \
         The page renders from the inline sprite and other surfaces fetch /icons.svg — a symbol \
         in one and not the other is a blank icon in half the app."
    );
}

#[test]
fn the_three_r10_entries_keep_the_artwork_contract() {
    let svg = web("icons.svg");
    for id in ["i-globe", "i-panel", "i-cpu"] {
        let start = svg
            .find(&format!("<symbol id=\"{id}\""))
            .unwrap_or_else(|| panic!("{id} is not in icons.svg at all"));
        let after = &svg[start..];
        let end = after.find("</symbol>").expect("symbol closed") + "</symbol>".len();
        let symbol = &after[..end];
        assert!(symbol.contains("viewBox=\"0 0 24 24\""), "{id}: must stay 24×24 — {symbol}");
        assert!(
            symbol.contains("stroke=\"currentColor\""),
            "{id}: must inherit the text colour — {symbol}"
        );
        assert!(
            symbol.contains("stroke-width=\"1.5\""),
            "{id}: must use the 1.5px stroke the rest of the set uses — {symbol}"
        );
    }
}
