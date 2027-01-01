//! v5.3.1 (B-08 review P2): source-level API parity between the real
//! sandbox provider and the portable fail-closed stub.
//!
//! The portable module is compiled only on targets that are neither Unix nor
//! Windows, so macOS/Linux/Windows CI never type-checks it against the real
//! provider. This test parses both source files on every host and fails when
//! a public function, struct, enum, const or type is renamed, added, removed
//! or has a different signature (parameter names are ignored; only types
//! matter, so `_argv` and `argv` are the same parameter).

use std::collections::BTreeMap;

const REAL: &str = include_str!("../src/sandbox_provider.rs");
const PORTABLE: &str = include_str!("../src/sandbox_provider_portable.rs");

fn strip_comments_and_strings(src: &str) -> String {
    let bytes: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == '/' && i + 1 < bytes.len() && bytes[i + 1] == '/' {
            while i < bytes.len() && bytes[i] != '\n' {
                i += 1;
            }
            out.push(' ');
            continue;
        }
        if c == '/' && i + 1 < bytes.len() && bytes[i + 1] == '*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == '*' && bytes[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
            continue;
        }
        if c == '"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == '\\' {
                    i += 2;
                } else if bytes[i] == '"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str(" \"\" ");
            continue;
        }
        // Char literal like '{' or '\n'; lifetimes ('a) are kept as-is.
        if c == '\'' && i + 2 < bytes.len() && bytes[i + 2] == '\'' {
            i += 3;
            out.push(' ');
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Normalize one parameter: drop the binding pattern (everything before the
/// first top-level single colon), keeping `self` receivers and the type.
fn normalize_param(param: &str) -> String {
    let p: String = param.split_whitespace().collect::<Vec<_>>().join(" ");
    let p = p.trim();
    if p.is_empty() {
        return String::new();
    }
    if p == "self" || p == "&self" || p == "&mut self" || p == "mut self" {
        return p.to_string();
    }
    let chars: Vec<char> = p.chars().collect();
    let mut depth = 0i32;
    let mut idx = None;
    for i in 0..chars.len() {
        match chars[i] {
            '(' | '[' | '<' => depth += 1,
            ')' | ']' | '>' => depth -= 1,
            ':' if depth == 0 => {
                let prev_colon = i > 0 && chars[i - 1] == ':';
                let next_colon = i + 1 < chars.len() && chars[i + 1] == ':';
                if !prev_colon && !next_colon {
                    idx = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    match idx {
        Some(i) => chars[i + 1..].iter().collect::<String>().trim().to_string(),
        None => p.to_string(),
    }
}

fn normalize_fn_sig(sig: &str) -> String {
    // Collapse whitespace.
    let collapsed = sig.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some(open) = collapsed.find('(') else {
        return collapsed;
    };
    let chars: Vec<char> = collapsed.chars().collect();
    let open_idx = collapsed[..open].chars().count();
    let mut depth = 0i32;
    let mut close_idx = None;
    for i in open_idx..chars.len() {
        match chars[i] {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close_idx = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close_idx else {
        return collapsed;
    };
    let prefix: String = chars[..open_idx].iter().collect();
    let params_raw: String = chars[open_idx + 1..close].iter().collect();
    let suffix: String = chars[close + 1..].iter().collect();
    // Split params on top-level commas.
    let mut params = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    for ch in params_raw.chars() {
        match ch {
            '(' | '[' | '<' => {
                depth += 1;
                current.push(ch);
            }
            ')' | ']' | '>' => {
                depth -= 1;
                current.push(ch);
            }
            ',' if depth == 0 => {
                params.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }
    if !current.trim().is_empty() {
        params.push(current);
    }
    let params: Vec<String> = params
        .iter()
        .map(|p| normalize_param(p))
        .filter(|p| !p.is_empty())
        .collect();
    let suffix = suffix.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{}({}){}", prefix, params.join(", "), suffix)
}

fn public_items(src: &str) -> BTreeMap<String, String> {
    let clean = strip_comments_and_strings(src);
    let chars: Vec<char> = clean.chars().collect();
    let mut items = BTreeMap::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_alphabetic() && (i == 0 || !is_ident_char(chars[i - 1])) {
            let start = i;
            while i < chars.len() && is_ident_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if word != "pub" {
                continue;
            }
            let mut j = i;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            // Skip visibility qualifiers such as pub(crate) / pub(super).
            if j < chars.len() && chars[j] == '(' {
                let mut depth = 0;
                while j < chars.len() {
                    if chars[j] == '(' {
                        depth += 1;
                    } else if chars[j] == ')' {
                        depth -= 1;
                        if depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                    j += 1;
                }
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
            }
            let kstart = j;
            while j < chars.len() && is_ident_char(chars[j]) {
                j += 1;
            }
            let kind: String = chars[kstart..j].iter().collect();
            if !matches!(kind.as_str(), "fn" | "struct" | "enum" | "const" | "type") {
                i = j;
                continue;
            }
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            let nstart = j;
            while j < chars.len() && is_ident_char(chars[j]) {
                j += 1;
            }
            let name: String = chars[nstart..j].iter().collect();
            if name.is_empty() {
                i = j;
                continue;
            }
            // Collect the item signature up to the first top-level '{' or ';'.
            let sig_start = kstart;
            let mut depth = 0i32;
            let mut end = j;
            while j < chars.len() {
                match chars[j] {
                    '(' | '[' => depth += 1,
                    ')' | ']' => depth -= 1,
                    '{' | ';' if depth == 0 => break,
                    _ => {}
                }
                j += 1;
                end = j;
            }
            let raw: String = chars[sig_start..end].iter().collect();
            let signature = if kind == "fn" {
                normalize_fn_sig(&raw)
            } else {
                raw.split_whitespace().collect::<Vec<_>>().join(" ")
            };
            items.insert(format!("{} {}", kind, name), signature);
            i = j;
        } else {
            i += 1;
        }
    }
    items
}

#[test]
fn portable_provider_exposes_the_same_public_api_as_the_real_one() {
    let real = public_items(REAL);
    let portable = public_items(PORTABLE);
    assert!(real.len() >= 40, "parser found too few public items: {}", real.len());
    assert_eq!(
        real.keys().collect::<Vec<_>>(),
        portable.keys().collect::<Vec<_>>(),
        "portable provider item set must match sandbox_provider.rs"
    );
    for (item, real_sig) in &real {
        let portable_sig = &portable[item];
        assert_eq!(
            portable_sig, real_sig,
            "signature drift for {item}:\n  real:     {real_sig}\n  portable: {portable_sig}"
        );
    }
}

#[test]
fn parser_normalizes_parameter_names_but_keeps_types() {
    let a = public_items("pub fn f(argv: &[String], mut cb: impl FnMut(u8) -> bool) -> usize { 0 }");
    let b = public_items("pub fn f(_argv: &[String], cb: impl FnMut(u8) -> bool) -> usize { 0 }");
    assert_eq!(a, b);
    let c = public_items("pub fn f(_argv: &[u8]) -> usize { 0 }");
    assert_ne!(a, c);
}
