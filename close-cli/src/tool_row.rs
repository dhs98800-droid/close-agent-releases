//! The text of one tool row, shared by the GUI and the CLI.
//!
//! v3.0 R6-C: the TUI used to describe a call in its own English words while the
//! web app used Chinese ones from an i18n table. Two sentences for one event is
//! two products. Every string here comes from close-core/data/tool-text.json
//! (generated into close-gui/web/tool_text.js for the browser), and the test
//! close-gui/tests/v300_tool_line_cli.rs renders the same fixtures on both sides
//! and compares them byte for byte.
//!
//! This module holds no terminal code: it is text in, text out, so the library
//! can expose it without dragging ratatui into the test binary.

/// What a call DID, for the run summary. The classes and their order are the
/// GUI's (`summaryCat`): think -> view files -> run commands -> edit -> search
/// -> other.
///
/// R24-D: the files a run looked at come BEFORE the commands it ran, and the
/// class reads "viewed" (view), not "read" - the row itself already says
/// "Read file" for the call itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Think,
    Read,
    Run,
    Write,
    Search,
    Other,
}

pub fn classify_tool(tool: &str) -> ToolKind {
    let t = tool.to_lowercase();
    match t.as_str() {
        "think" | "thinking" | "reason" | "reasoning" => ToolKind::Think,
        "run_shell" | "cargo_exec" | "python_exec" | "bash" | "shell" | "run_command"
        | "exec_command" => ToolKind::Run,
        "read_file" | "read_multiple_files" | "read" | "view_image" | "read_image"
        | "view_task" => ToolKind::Read,
        "write_file" | "create_file" | "edit_file" | "multi_edit" | "apply_patch"
        | "smart_patch" | "smart_apply" | "delete_file" => ToolKind::Write,
        "grep" | "grep_files" | "smart_grep" | "search" | "glob" | "glob_files"
        | "find_files" | "list_dir" | "directory_tree" | "ls" | "web_search"
        | "fetch_page" | "web_fetch" => ToolKind::Search,
        _ => ToolKind::Other,
    }
}

/// An English template from the shared tool-text table, filled. The CLI/TUI is
/// English-only, so every tool-row and receipt lookup reads the "en" table.
fn en_text(key: &str, vars: &[(&str, &str)]) -> String {
    close_core::tool_text::table().text("en", key, vars)
}

/// "Thought 2 times, ran 3 commands" — one English sentence for a whole run.
///
/// Zero-count classes are omitted: a summary that says "viewed 0 files" is a
/// template, not a report. The wording and the joining comma come from the
/// shared table (`close-core/data/tool-text.json`), the same one the GUI reads,
/// so the two front ends cannot describe one run in two different sentences.
pub fn receipt_for(calls: &[(&str, u64)]) -> String {
    receipt_for_lang(crate::i18n::Lang::En, calls)
}

/// The whole run duration in English, from the same template the GUI uses.
pub fn turn_receipt_text(ms: u64) -> String {
    turn_receipt_text_lang(crate::i18n::Lang::En, ms)
}

/// Run receipt. The CLI/TUI is English-only: the `lang` argument is kept for
/// source compatibility and always resolves to the English sentence.
pub fn receipt_for_lang(_lang: crate::i18n::Lang, calls: &[(&str, u64)]) -> String {
    let mut counts = [0usize; 6];
    for (tool, _dur) in calls {
        counts[classify_tool(tool) as usize] += 1;
    }
    let keys = ["sum.think", "sum.read", "sum.run", "sum.write", "sum.search", "sum.other"];
    let mut parts: Vec<String> = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        if counts[i] == 0 {
            continue;
        }
        parts.push(en_text(key, &[("n", &counts[i].to_string())]));
    }
    let sep = en_text("sum.join", &[]);
    parts.join(if sep.is_empty() { ", " } else { &sep })
}

/// Turn duration line in English ("1s total", "7m 55s total"). Kept language-
/// aware for source compatibility; the CLI always chooses English.
pub fn turn_receipt_text_lang(_lang: crate::i18n::Lang, ms: u64) -> String {
    if ms == 0 {
        return String::new();
    }
    let secs = (ms + 500) / 1000;
    let d = if secs < 60 {
        en_text("dur.sec", &[("s", &secs.to_string())])
    } else {
        en_text(
            "dur.min",
            &[("m", &(secs / 60).to_string()), ("s", &(secs % 60).to_string())],
        )
    };
    en_text("turn.total", &[("d", &d)])
}

/// The character that stands in for a row's icon in a terminal.
pub fn row_icon(tool: &str) -> &'static str {
    let class = match classify_tool(tool) {
        ToolKind::Think => "think",
        ToolKind::Run => "run",
        ToolKind::Read => "read",
        ToolKind::Write => "write",
        ToolKind::Search => "search",
        ToolKind::Other => {
            if tool.starts_with("spawn_agent") || tool.starts_with("consult_adv") {
                "agent"
            } else {
                "other"
            }
        }
    };
    close_core::tool_text::table().icon(class)
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Cut at the TAIL: the head names the binary and the subcommand.
fn clip_tail(s: &str, max: usize) -> String {
    let text = one_line(s);
    let n = text.chars().count();
    if n <= max {
        return text;
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// v4.3.1: terminal display columns of one glyph (no external dependency:
/// CJK/fullwidth/emoji are two cells, zero-width marks none, tab four).
fn glyph_cols(c: char) -> usize {
    let cp = c as u32;
    if c == '\t' {
        return 4;
    }
    if cp < 0x20 || (0x7F..=0x9F).contains(&cp) {
        return 0;
    }
    let zero = matches!(cp,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x200B..=0x200F
        | 0x202A..=0x202E | 0x2060..=0x2064 | 0x20D0..=0x20FF | 0xFE00..=0xFE0F
        | 0xFE20..=0xFE2F | 0xFEFF | 0x1F3FB..=0x1F3FF | 0xE0100..=0xE01EF);
    if zero {
        return 0;
    }
    let wide = matches!(cp,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF | 0xA000..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F000..=0x1FAFF);
    if wide { 2 } else { 1 }
}

fn cols_width(s: &str) -> usize {
    s.chars().map(glyph_cols).sum()
}

/// v4.3.1: cut at the tail measured in display columns (CJK/emoji wide). The
/// ellipsis itself costs one column and only appears when text is cut.
fn clip_tail_cols(s: &str, max: usize) -> String {
    let line = one_line(s);
    if max == 0 {
        return String::new();
    }
    if cols_width(&line) <= max {
        return line;
    }
    if max == 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in line.chars() {
        let cw = glyph_cols(ch);
        if used + cw > max - 1 {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

fn base_name(p: &str) -> String {
    let s = one_line(p);
    let s = s.trim_end_matches(['/', '\\']);
    match s.rsplit(['/', '\\']).next() {
        Some(b) => b.to_string(),
        None => s.to_string(),
    }
}

fn host_of(u: &str) -> String {
    let s = one_line(u);
    let rest = match s.find("://") {
        Some(i) => &s[i + 3..],
        None => return String::new(),
    };
    rest.split(['/', '?', '#']).next().unwrap_or("").to_string()
}

fn count_lines(result: Option<&str>) -> i64 {
    match result {
        None => -1,
        Some(t) => t.lines().filter(|l| !l.trim().is_empty()).count() as i64,
    }
}

/// v3.0 R7-A: the added / removed lines the call actually carried, or `None`
/// when it carried no diff at all. `None` is not zero: a row that prints -0
/// for a payload nobody diffed is a number the app invented.
fn patch_counts(args: &serde_json::Value) -> (Option<usize>, Option<usize>) {
    let src = ["patch", "diff", "input"]
        .iter()
        .find_map(|k| args.get(*k).and_then(|v| v.as_str()))
        .unwrap_or("");
    let mut add = 0;
    let mut del = 0;
    let mut saw = false;
    for l in src.split('\n') {
        if l.starts_with("+++") || l.starts_with("---") {
            continue;
        }
        if l.starts_with('+') {
            add += 1;
            saw = true;
        } else if l.starts_with('-') {
            del += 1;
            saw = true;
        }
    }
    if saw {
        (Some(add), Some(del))
    } else {
        (None, None)
    }
}

fn patch_target(args: &serde_json::Value) -> String {
    let src = ["patch", "diff"]
        .iter()
        .find_map(|k| args.get(*k).and_then(|v| v.as_str()))
        .unwrap_or("");
    for line in src.lines() {
        let t = line.trim();
        for head in ["*** Update File:", "*** Add File:", "*** Delete File:"] {
            if let Some(rest) = t.strip_prefix(head) {
                return base_name(rest.trim());
            }
        }
    }
    String::new()
}

fn field(args: &serde_json::Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = args.get(*k).and_then(|v| v.as_str()) {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    String::new()
}

fn clip_plain(s: &str, max: usize) -> String {
    one_line(s).chars().take(max).collect()
}

/// v3.0.11: the GUI's `usableArgText` — a scalar that can be printed as a
/// one-line summary, never a nested object, JSON blob, literal or quoted value.
fn usable_arg_text(v: &serde_json::Value) -> String {
    let raw = match v {
        serde_json::Value::Null => return String::new(),
        serde_json::Value::Object(_) | serde_json::Value::Array(_) => return String::new(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
    };
    let s = clip_plain(&raw, 200);
    if s.is_empty() {
        return String::new();
    }
    if !s.starts_with('{') && !s.starts_with('[') {
        if s == "null" || s == "true" || s == "false" {
            return String::new();
        }
        if s.starts_with('"') && s.ends_with('"') {
            return String::new();
        }
        return s;
    }
    String::new()
}

/// v3.0.11: the GUI's `summarizeArgs` — one ordered key list and its prefixes,
/// so an unknown tool prints the same summary on both front ends.
fn summarize_args_width(a: &serde_json::Value, extra: usize) -> String {
    let obj = match a.as_object() {
        Some(m) => m,
        None => return usable_arg_text(a),
    };
    if obj.is_empty() {
        return String::new();
    }
    const ARG_KEYS: [&str; 12] = [
        "command", "cmd", "path", "file_path", "name", "query", "pattern", "url", "goal",
        "task", "code", "preview",
    ];
    for k in ARG_KEYS {
        let val = match obj.get(k) {
            Some(v) => v,
            None => continue,
        };
        let s = usable_arg_text(val);
        if s.is_empty() {
            continue;
        }
        if k == "command" || k == "cmd" {
            let raw = match val {
                serde_json::Value::String(v) => v.clone(),
                other => other.to_string(),
            };
            return format!("$ {}", clip_plain(&raw, 90 + extra));
        }
        if k == "pattern" {
            return format!("pattern: {}", clip_plain(&s, 60 + extra));
        }
        if k == "query" {
            return format!("query: {}", clip_plain(&s, 80 + extra));
        }
        if k == "code" {
            return format!("code: {}", clip_plain(&s, 80 + extra));
        }
        return clip_plain(&s, 80 + extra);
    }
    String::new()
}

fn json_ws(c: char) -> bool {
    c == ' ' || c == '\t' || c == '\n' || c == '\r'
}

fn json_parse_string(s: &[char], i: &mut usize) -> (String, bool) {
    *i += 1; // opening quote
    let n = s.len();
    let mut out = String::new();
    let mut closed = false;
    while *i < n {
        let c = s[*i];
        *i += 1;
        if c == '"' {
            closed = true;
            break;
        }
        if c == '\\' {
            if *i >= n {
                break;
            }
            let e = s[*i];
            *i += 1;
            match e {
                '"' | '\\' | '/' => out.push(e),
                'b' => out.push('\u{0008}'),
                'f' => out.push('\u{000C}'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    if *i + 4 <= n {
                        let hex: String = s[*i..*i + 4].iter().collect();
                        match u32::from_str_radix(&hex, 16) {
                            Ok(code) => {
                                if let Some(ch) = char::from_u32(code) {
                                    out.push(ch);
                                }
                                *i += 4;
                            }
                            Err(_) => break,
                        }
                    } else {
                        break;
                    }
                }
                _ => out.push(e),
            }
        } else {
            out.push(c);
        }
    }
    (out, closed)
}

fn json_skip_container(s: &[char], i: &mut usize) -> bool {
    let n = s.len();
    let mut depth = 0i32;
    let mut in_str = false;
    while *i < n {
        let c = s[*i];
        *i += 1;
        if in_str {
            if c == '\\' {
                if *i < n {
                    *i += 1;
                }
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            continue;
        }
        if c == '"' {
            in_str = true;
        } else if c == '{' || c == '[' {
            depth += 1;
        } else if c == '}' || c == ']' {
            depth -= 1;
            if depth <= 0 {
                return true;
            }
        }
    }
    false
}

/// Parse one value at `*i`: returns (value if a scalar/string, truncated).
fn json_parse_value(
    s: &[char],
    i: &mut usize,
) -> Option<(Option<serde_json::Value>, bool)> {
    let n = s.len();
    while *i < n && json_ws(s[*i]) {
        *i += 1;
    }
    if *i >= n {
        return None;
    }
    let c = s[*i];
    if c == '"' {
        let (val, closed) = json_parse_string(s, i);
        return Some((Some(serde_json::Value::String(val)), !closed));
    }
    if c == '{' || c == '[' {
        let closed = json_skip_container(s, i);
        return Some((None, !closed));
    }
    let start = *i;
    while *i < n {
        let ch = s[*i];
        if ch == ',' || ch == '}' || ch == ']' || json_ws(ch) {
            break;
        }
        *i += 1;
    }
    let tok: String = s[start..*i].iter().collect();
    if tok.is_empty() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(&tok).ok()?;
    Some((Some(val), false))
}

/// v3.0.11: scan the top-level fields of a (possibly truncated) JSON object
/// prefix. Mirrors the GUI's `scanJsonObjectPrefix` field for field.
fn scan_json_object_prefix(text: &str) -> serde_json::Map<String, serde_json::Value> {
    let s: Vec<char> = text.chars().collect();
    let n = s.len();
    let mut i = 0usize;
    let mut obj = serde_json::Map::new();
    while i < n && json_ws(s[i]) {
        i += 1;
    }
    if i >= n || s[i] != '{' {
        return obj;
    }
    i += 1;
    while i < n {
        while i < n && json_ws(s[i]) {
            i += 1;
        }
        if i >= n {
            break;
        }
        if s[i] == '}' {
            break;
        }
        if s[i] != '"' {
            break;
        }
        let (key, key_closed) = json_parse_string(&s, &mut i);
        if !key_closed {
            break;
        }
        while i < n && json_ws(s[i]) {
            i += 1;
        }
        if i >= n || s[i] != ':' {
            break;
        }
        i += 1;
        let parsed = match json_parse_value(&s, &mut i) {
            Some(p) => p,
            None => break,
        };
        let (val, truncated) = parsed;
        if let Some(v) = val {
            obj.insert(key, v);
        }
        if truncated {
            break;
        }
        while i < n && json_ws(s[i]) {
            i += 1;
        }
        if i < n && s[i] == ',' {
            i += 1;
            continue;
        }
        break;
    }
    obj
}

fn recover_preview_text(text: &str) -> Option<(serde_json::Value, bool)> {
    let trimmed = text.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if parsed.is_object() {
            return Some((parsed, true));
        }
    }
    let map = scan_json_object_prefix(trimmed);
    Some((serde_json::Value::Object(map), false))
}

/// v3.0.11: parse the persisted arguments, recovering the original object from
/// a salvage `{"preview":"<raw json>"}` wrapper. Returns (args, complete,
/// from_preview).
fn parse_tool_args(args: &str) -> (serde_json::Value, bool, bool) {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return (serde_json::Value::Null, true, false);
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(obj) = v.as_object() {
            // The salvage wrapper is only `preview`; the protocol's ToolCallArgs
            // may also carry its byte/truncated metadata. Any other key is a
            // real argument and must not be replaced.
            let meta_only = obj
                .keys()
                .all(|k| matches!(k.as_str(), "preview" | "bytes" | "truncated" | "full"));
            if meta_only {
                if let Some(prev) = obj.get("preview").and_then(|x| x.as_str()) {
                    let pt = prev.trim();
                    if pt.starts_with('{') {
                        if let Some((rec, complete)) = recover_preview_text(pt) {
                            return (rec, complete, true);
                        }
                    }
                }
            }
        }
        if v.is_object() || v.is_null() {
            return (v, true, false);
        }
        return (serde_json::Value::Null, true, false);
    }
    if trimmed.starts_with('{') {
        let map = scan_json_object_prefix(trimmed);
        return (serde_json::Value::Object(map), false, false);
    }
    (serde_json::Value::Null, true, false)
}

fn done_row(tool: &str) -> (&'static str, Vec<(&'static str, String)>) {
    ("line.done", vec![("name", clip_tail(tool, 24))])
}

/// v3.0.11: the object name a SUCCESSFUL call reported in its own output.
/// Only the name is taken; no count or size is read from the result text.
/// Mirrors the GUI's `resultObjectName` line for line.
fn result_object_name(tool: &str, result: Option<&str>) -> String {
    let t = tool.to_lowercase();
    let text = match result {
        Some(s) => s,
        None => "",
    };
    if text.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = text.split('\n').collect();
    if t == "write_file" || t == "create_file" {
        for line in &lines {
            if !line.starts_with("wrote ") {
                continue;
            }
            if let Some(at) = line.find(" bytes to ") {
                let mut path = line[at + 10..].trim().to_string();
                if let Some(open) = path.rfind(" (") {
                    if path.ends_with(')') {
                        path = path[..open].trim().to_string();
                    }
                }
                if !path.is_empty() {
                    return base_name(&path);
                }
            }
        }
        return String::new();
    }
    if t == "edit_file" || t == "multi_edit" {
        for line in &lines {
            if let Some(rest) = line.strip_prefix("edited:") {
                return base_name(rest.trim());
            }
        }
        return String::new();
    }
    if t == "delete_file" {
        for line in &lines {
            if let Some(rest) = line.strip_prefix("moved to trash:") {
                let rest = rest.trim();
                let path = match rest.find(" -> ") {
                    Some(i) => rest[..i].trim(),
                    None => rest,
                };
                if !path.is_empty() {
                    return base_name(path);
                }
            }
        }
        return String::new();
    }
    if t == "smart_apply" {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
            let ok_not_false = v
                .get("ok")
                .map(|x| x != &serde_json::Value::Bool(false))
                .unwrap_or(true);
            if ok_not_false {
                if let Some(p) = v.get("path").and_then(|x| x.as_str()) {
                    return base_name(p);
                }
            }
        }
        return String::new();
    }
    if t == "apply_patch" {
        if lines.is_empty() || !lines[0].starts_with("Success.") {
            return String::new();
        }
        for line in lines.iter().skip(1) {
            if line.starts_with("R ") {
                if let Some(a) = line.find(" -> ") {
                    let after = &line[a + 4..];
                    let end = after.find(" (+").unwrap_or(after.len());
                    let target = after[..end].trim();
                    if !target.is_empty() {
                        return base_name(target);
                    }
                }
                continue;
            }
            if line.starts_with("M ") || line.starts_with("A ") || line.starts_with("D ") {
                if let Some(plus) = line.find(" (+") {
                    if plus > 2 {
                        let target = line[2..plus].trim();
                        if !target.is_empty() {
                            return base_name(target);
                        }
                    }
                }
                continue;
            }
            let suffix = " (no change)";
            if line.starts_with("  ") && line.ends_with(suffix) {
                let target = line[..line.len() - suffix.len()].trim();
                if !target.is_empty() {
                    return base_name(target);
                }
            }
        }
        return String::new();
    }
    if t == "smart_patch" {
        for line in &lines {
            if let Some(rest) = line.strip_prefix("+++ b/") {
                return base_name(rest.trim());
            }
            if let Some(rest) = line.strip_prefix("## ") {
                return base_name(rest.trim());
            }
        }
        return String::new();
    }
    if t == "read_file" || t == "read_multiple_files" || t == "read" {
        for line in &lines {
            if let Some(rest) = line.strip_prefix("path:") {
                let mut value = rest.trim().to_string();
                if let Some(open) = value.rfind(" (") {
                    if value.ends_with(')') {
                        value = value[..open].trim().to_string();
                    }
                }
                if !value.is_empty() {
                    return base_name(&value);
                }
            }
        }
        return String::new();
    }
    if t == "list_dir" {
        if let Some(line) = lines.first() {
            if let Some(at) = line.find(" in ") {
                let mut rest = line[at + 4..].trim();
                if let Some(r) = rest.strip_suffix(':') {
                    rest = r.trim();
                }
                if !rest.is_empty() {
                    return base_name(rest);
                }
            }
        }
        return String::new();
    }
    if t == "directory_tree" {
        if let Some(line) = lines.first() {
            let first = line.trim().trim_end_matches(['/', '\\']);
            if !first.is_empty() {
                return base_name(first);
            }
        }
        return String::new();
    }
    if t == "glob_files" || t == "glob" || t == "find_files" {
        if let Some(line) = lines.first() {
            let marker = " for `";
            if let Some(at) = line.find(marker) {
                let rest = &line[at + marker.len()..];
                if let Some(end) = rest.find('`') {
                    return base_name(&rest[..end]);
                }
            }
        }
        return String::new();
    }
    if t == "grep"
        || t == "grep_files"
        || t == "smart_grep"
        || t == "search"
        || t == "find_symbol"
        || t == "find_references"
    {
        if t == "smart_grep" {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
                if let Some(p) = v.get("pattern").and_then(|x| x.as_str()) {
                    if !p.is_empty() {
                        return p.trim().to_string();
                    }
                }
            }
        }
        for line in lines.iter().take(3) {
            let starts_ok = line
                .chars()
                .next()
                .map(|c| c.is_ascii_digit())
                .unwrap_or(false)
                || line.starts_with("no ");
            if !starts_ok {
                continue;
            }
            let (idx, skip) = if let Some(i) = line.find(" for '") {
                (i, 6usize)
            } else if let Some(i) = line.find(" of '") {
                (i, 5usize)
            } else {
                continue;
            };
            let rest = &line[idx + skip..];
            if let Some(end) = rest.rfind('\'') {
                let val = rest[..end].trim();
                if !val.is_empty() {
                    return val.to_string();
                }
            }
        }
        return String::new();
    }
    if t == "web_search" {
        for line in lines.iter().take(3) {
            if let Some(rest) = line.strip_prefix("no results for '") {
                if let Some(end) = rest.rfind('\'') {
                    let val = rest[..end].trim();
                    if !val.is_empty() {
                        return val.to_string();
                    }
                }
            }
        }
        return String::new();
    }
    if t == "fetch_page" || t == "web_fetch" {
        if let Some(line) = lines.first() {
            if let Some(rest) = line.strip_prefix("url:") {
                let u = rest.trim();
                if !u.is_empty() {
                    let h = host_of(u);
                    return if h.is_empty() { clip_tail(u, 40) } else { h };
                }
            }
        }
        return String::new();
    }
    String::new()
}

/// The row a call gets, as text — the SAME sentence the GUI prints (English).
///
/// Every word comes from `close-core/data/tool-text.json`; this function only
/// decides which template applies and what fills it. No Chinese literal lives
/// in the CLI, so the two front ends cannot drift. The terminal is English-only
/// in 5.0.0; the language argument below is accepted for compatibility and
/// always resolves to the English table.
pub fn tool_row_text(tool: &str, args: &str, ok: bool, result: Option<&str>) -> String {
    tool_row_text_lang("en", tool, args, ok, result)
}

/// Language-accepting row text. The CLI is English-only, so any `lang`
/// argument ("zh", "ja", ...) resolves to the English tool-text table.
pub fn tool_row_text_lang(_lang: &str, tool: &str, args: &str, ok: bool, result: Option<&str>) -> String {
    tool_row_text_lang_inner("en", tool, args, ok, result, None)
}

/// v4.3.1: width-aware tool row. `width` is the number of terminal display
/// columns available for the row (the frame width minus the icon gutter), the
/// same unit crossterm/ratatui report on macOS, Windows and Linux. Inner
/// argument clips grow with the extra room and the tail cut is measured in
/// display columns (CJK/emoji two, zero-width marks none, tabs expanded).
pub fn tool_row_text_lang_width(
    _lang: &str,
    tool: &str,
    args: &str,
    ok: bool,
    result: Option<&str>,
    width: usize,
) -> String {
    tool_row_text_lang_inner("en", tool, args, ok, result, Some(width.max(8)))
}

fn tool_row_text_lang_inner(
    _lang: &str,
    tool: &str,
    args: &str,
    ok: bool,
    result: Option<&str>,
    width: Option<usize>,
) -> String {
    // 5.0.0: CLI/TUI is English-only; every template lookup uses "en".
    let lang = "en";
    let extra = width.map(|w| w.saturating_sub(80)).unwrap_or(0);
    let ctail = |s: &str, base: usize| clip_tail(s, base.saturating_add(extra));
    let (v, complete, from_preview) = parse_tool_args(args);
    let t = tool.to_lowercase();
    let unknown = close_core::tool_text::table().template(lang, "unknown").unwrap_or("").to_string();
    let n_or_unknown = |n: i64| if n < 0 { unknown.clone() } else { n.to_string() };

    let (key, vars): (&str, Vec<(&str, String)>) = match t.as_str() {
        "run_shell" | "python_exec" | "cargo_exec" | "bash" | "shell" | "run_command"
        | "exec_command" => {
            let cmd = field(&v, &["command", "cmd"]);
            if cmd.is_empty() {
                if ok {
                    done_row(tool)
                } else if from_preview {
                    ("line.run", vec![("cmd", String::new())])
                } else {
                    // R24-B: a call whose arguments could not be read says so.
                    ("line.run.noparams", vec![])
                }
            } else {
                ("line.run", vec![("cmd", ctail(&cmd, 64))])
            }
        }
        "read_file" | "read_multiple_files" | "read" => {
            let mut name = base_name(&field(&v, &["path", "file_path"]));
            let mut from_result = false;
            if name.is_empty() && ok {
                let rn = result_object_name(&t, result);
                if !rn.is_empty() {
                    name = rn;
                    from_result = true;
                }
            }
            if name.is_empty() {
                if ok {
                    done_row(tool)
                } else if from_preview {
                    ("line.read.plain", vec![("name", String::new())])
                } else {
                    // R24-B: no path means no file name to print.
                    ("line.read.noparams", vec![])
                }
            } else if from_result {
                // Only the object name comes from the result, never a count.
                ("line.read.plain", vec![("name", name)])
            } else {
                let num = |key: &str| -> Option<u64> {
                    v.get(key).and_then(|x| {
                        x.as_u64()
                            .or_else(|| x.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
                    })
                };
                let from = num("start_line").or_else(|| num("offset"));
                let mut to = num("end_line");
                let lim = num("limit");
                if to.is_none() {
                    if let (Some(f), Some(l)) = (from, lim) {
                        to = Some(f.saturating_add(l).saturating_sub(1));
                    }
                }
                if from.is_some() || to.is_some() {
                    let start = from.unwrap_or(1);
                    let end = match to {
                        Some(t) => t.to_string(),
                        None => "…".to_string(),
                    };
                    (
                        "line.read.range",
                        vec![("name", name), ("from", start.to_string()), ("to", end)],
                    )
                } else {
                    let n = if ok { count_lines(result) } else { -1 };
                    if n > 0 {
                        ("line.read.whole", vec![("name", name), ("n", n.to_string())])
                    } else {
                        ("line.read.plain", vec![("name", name)])
                    }
                }
            }
        }
        "write_file" | "create_file" => {
            let mut name = base_name(&field(&v, &["path", "file_path"]));
            let mut from_result = false;
            if name.is_empty() && ok {
                let rn = result_object_name(&t, result);
                if !rn.is_empty() {
                    name = rn;
                    from_result = true;
                }
            }
            if name.is_empty() {
                if ok {
                    done_row(tool)
                } else if from_preview {
                    ("line.edit", vec![("name", String::new())])
                } else {
                    // R24-B: "{}" is not a file name.
                    ("line.edit.noparams", vec![])
                }
            } else if from_result {
                let del = if t == "create_file" { Some(0) } else { None };
                (
                    "line.edit",
                    vec![("name", name), ("count", edit_count_text(lang, None, del))],
                )
            } else {
                let content = field(&v, &["content"]);
                let n = if content.is_empty() { 0 } else { content.split('\n').count() };
                // v3.0 R7-A: a create_file removes nothing (the file did not
                // exist); a write_file may overwrite, and the call does not carry
                // what it replaced, so that number is unknown rather than zero.
                // v3.0.11: a truncated/recovered payload has no line count.
                let add = if complete { Some(n) } else { None };
                let del = if t == "create_file" { Some(0) } else { None };
                (
                    "line.edit",
                    vec![("name", name), ("count", edit_count_text(lang, add, del))],
                )
            }
        }
        "apply_patch" | "edit_file" | "multi_edit" | "smart_patch" | "smart_apply" => {
            let (add, del) = if complete { patch_counts(&v) } else { (None, None) };
            let mut name = {
                let p = patch_target(&v);
                if p.is_empty() { base_name(&field(&v, &["path", "file_path"])) } else { p }
            };
            let mut from_result = false;
            if name.is_empty() && ok {
                let rn = result_object_name(&t, result);
                if !rn.is_empty() {
                    name = rn;
                    from_result = true;
                }
            }
            if name.is_empty() {
                if ok {
                    done_row(tool)
                } else if from_preview {
                    ("line.edit", vec![("name", String::new())])
                } else {
                    ("line.edit.noparams", vec![])
                }
            } else if from_result {
                ("line.edit", vec![("name", name), ("count", edit_count_text(lang, None, None))])
            } else {
                ("line.edit", vec![("name", name), ("count", edit_count_text(lang, add, del))])
            }
        }
        "grep" | "grep_files" | "smart_grep" | "search" => {
            let pattern = field(&v, &["pattern", "query", "regex", "needle"]);
            if pattern.is_empty() && ok {
                let rn = result_object_name(&t, result);
                if !rn.is_empty() {
                    (
                        "line.search",
                        vec![("pattern", ctail(&rn, 40)), ("n", unknown.clone())],
                    )
                } else {
                    done_row(tool)
                }
            } else {
                (
                    "line.search",
                    vec![
                        ("pattern", ctail(&pattern, 40)),
                        ("n", n_or_unknown(if ok { count_lines(result) } else { -1 })),
                    ],
                )
            }
        }
        "list_dir" | "glob_files" | "glob" | "find_files" | "ls" | "directory_tree" => {
            let raw = base_name(&field(&v, &["path", "dir", "root", "pattern"]));
            if raw.is_empty() && ok {
                let rn = result_object_name(&t, result);
                if !rn.is_empty() {
                    (
                        "line.list",
                        vec![("name", rn), ("n", unknown.clone())],
                    )
                } else {
                    done_row(tool)
                }
            } else {
                let name = if raw.is_empty() { ".".to_string() } else { raw };
                (
                    "line.list",
                    vec![
                        ("name", name),
                        ("n", n_or_unknown(if ok { count_lines(result) } else { -1 })),
                    ],
                )
            }
        }
        "find_symbol" => {
            let name = field(&v, &["name", "symbol", "query"]);
            if name.is_empty() && ok {
                let rn = result_object_name(&t, result);
                if !rn.is_empty() {
                    (
                        "line.symbol",
                        vec![("name", rn), ("n", unknown.clone())],
                    )
                } else {
                    done_row(tool)
                }
            } else {
                (
                    "line.symbol",
                    vec![
                        ("name", name),
                        ("n", n_or_unknown(if ok { count_lines(result) } else { -1 })),
                    ],
                )
            }
        }
        "find_references" => {
            let name = field(&v, &["name", "symbol", "query"]);
            if name.is_empty() && ok {
                let rn = result_object_name(&t, result);
                if !rn.is_empty() {
                    (
                        "line.refs",
                        vec![("name", rn), ("n", unknown.clone())],
                    )
                } else {
                    done_row(tool)
                }
            } else {
                (
                    "line.refs",
                    vec![
                        ("name", name),
                        ("n", n_or_unknown(if ok { count_lines(result) } else { -1 })),
                    ],
                )
            }
        }
        "web_search" => {
            let query = field(&v, &["query", "q"]);
            if query.is_empty() && ok {
                let rn = result_object_name(&t, result);
                if !rn.is_empty() {
                    (
                        "line.web",
                        vec![("query", ctail(&rn, 40)), ("n", unknown.clone())],
                    )
                } else {
                    done_row(tool)
                }
            } else {
                let lines = if ok { count_lines(result) } else { -1 };
                let found = if lines < 0 {
                    -1
                } else {
                    std::cmp::max(1, (lines as f64 / 3.0).round() as i64)
                };
                (
                    "line.web",
                    vec![("query", ctail(&query, 40)), ("n", n_or_unknown(found))],
                )
            }
        }
        "fetch_page" | "web_fetch" => {
            let url = field(&v, &["url"]);
            let mut host = host_of(&url);
            if host.is_empty() {
                host = ctail(&url, 40);
            }
            if host.is_empty() && ok {
                let rn = result_object_name(&t, result);
                if !rn.is_empty() {
                    ("line.fetch", vec![("host", rn)])
                } else {
                    done_row(tool)
                }
            } else {
                ("line.fetch", vec![("host", host)])
            }
        }
        "view_task" => ("line.task", vec![]),
        "spawn_agent" | "close_dispatch" => {
            let name = {
                let title = field(&v, &["title"]);
                if !title.is_empty() {
                    ctail(&title, 24)
                } else {
                    let task = field(&v, &["task", "goal", "description"]);
                    let first = task.split(['\n', '\u{3002}', '\u{ff1b}', ';']).next().unwrap_or("").to_string();
                    let c = ctail(&first, 24);
                    if c.is_empty() { "subagent".to_string() } else { c }
                }
            };
            (if ok { "line.agent.done" } else { "line.agent.start" }, vec![("name", name)])
        }
        "consult_advisor" => {
            let model = ctail(&field(&v, &["model", "profile"]), 32);
            if model.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.advisor", vec![("model", model)])
            }
        }
        "todo_write" => {
            let arr = v
                .get("todos")
                .or_else(|| v.get("items"))
                .and_then(|x| x.as_array());
            let n = match arr {
                Some(a) => a.len().to_string(),
                None => {
                    if complete {
                        "0".to_string()
                    } else {
                        unknown.clone()
                    }
                }
            };
            ("line.todo", vec![("n", n)])
        }
        "ask_user" => {
            let q = ctail(&field(&v, &["question"]), 32);
            if q.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.ask", vec![("q", q)])
            }
        }
        "tool_help" => {
            let name = field(&v, &["name", "tool"]);
            if name.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.help", vec![("name", name)])
            }
        }
        "use_skill" => {
            let name = field(&v, &["name", "skill"]);
            if name.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.skill", vec![("name", name)])
            }
        }
        "generate_image" => {
            let prompt = ctail(&field(&v, &["prompt"]), 32);
            if prompt.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.image", vec![("prompt", prompt)])
            }
        }
        "delete_file" => {
            let name = base_name(&field(&v, &["path", "file_path"]));
            if name.is_empty() && ok {
                let rn = result_object_name(&t, result);
                if !rn.is_empty() {
                    ("line.delete", vec![("name", rn)])
                } else {
                    done_row(tool)
                }
            } else {
                ("line.delete", vec![("name", name)])
            }
        }
        other if other.starts_with("workspace_") => {
            let action = {
                let a = field(&v, &["action", "kind"]);
                if a.is_empty() {
                    other.chars().skip(10).collect()
                } else {
                    a
                }
            };
            let target = ctail(&field(&v, &["target", "path"]), 40);
            if target.is_empty() && ok {
                done_row(tool)
            } else {
                (
                    "line.workspace",
                    vec![("action", action), ("target", target)],
                )
            }
        }
        "context_budget" | "context_checkpoint" | "new_context_window" => {
            let key = match t.as_str() {
                "context_budget" => "line.context_budget",
                "context_checkpoint" => "line.context_checkpoint",
                _ => "line.new_context_window",
            };
            (key, vec![])
        }
        "schedule_create" => {
            let title = ctail(&field(&v, &["title"]), 40);
            if title.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.schedule_create", vec![("title", title)])
            }
        }
        "schedule_list" => ("line.schedule_list", vec![]),
        "schedule_view" | "schedule_edit" => {
            let id = ctail(&field(&v, &["id", "task_id", "schedule_id"]), 24);
            let key = if t == "schedule_view" { "line.schedule_view" } else { "line.schedule_edit" };
            if id.is_empty() && ok {
                done_row(tool)
            } else {
                (key, vec![("id", id)])
            }
        }
        "get_goal" => ("line.get_goal", vec![]),
        "create_goal" => {
            let objective = ctail(&field(&v, &["objective"]), 40);
            if objective.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.create_goal", vec![("objective", objective)])
            }
        }
        "update_goal" => {
            let id = ctail(&field(&v, &["goal_id", "id"]), 24);
            let action = ctail(&field(&v, &["action"]), 16);
            if id.is_empty() && action.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.update_goal", vec![("id", id), ("action", action)])
            }
        }
        "team_task_create" => {
            let subject = ctail(&field(&v, &["subject", "title"]), 40);
            if subject.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.team_task_create", vec![("subject", subject)])
            }
        }
        "team_task_list" => ("line.team_task_list", vec![]),
        "team_task_get" => {
            let id = ctail(&field(&v, &["task_id", "id"]), 24);
            if id.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.team_task_get", vec![("id", id)])
            }
        }
        "team_task_update" => {
            let id = ctail(&field(&v, &["task_id", "id"]), 24);
            let action = ctail(&field(&v, &["action"]), 16);
            if id.is_empty() && action.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.team_task_update", vec![("id", id), ("action", action)])
            }
        }
        "workflow" => {
            let name = ctail(&field(&v, &["definition", "name"]), 32);
            if name.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.workflow", vec![("name", name)])
            }
        }
        "ralph" => {
            let objective = ctail(&field(&v, &["objective"]), 40);
            if objective.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.ralph", vec![("objective", objective)])
            }
        }
        "memory_write" => {
            let text = ctail(&field(&v, &["text", "content"]), 40);
            if text.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.memory_write", vec![("text", text)])
            }
        }
        "memory_search" => {
            let query = ctail(&field(&v, &["query", "q"]), 32);
            if query.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.memory_search", vec![("query", query)])
            }
        }
        "memory_list" => ("line.memory_list", vec![]),
        "memory_delete" | "memory_remove" => {
            let id = ctail(&field(&v, &["id"]), 24);
            if id.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.memory_delete", vec![("id", id)])
            }
        }
        "fork_agent" => {
            let task = ctail(&field(&v, &["task", "title"]), 32);
            if task.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.fork_agent", vec![("task", task)])
            }
        }
        "delegate_external_agent" => {
            let provider = ctail(&field(&v, &["provider"]), 16);
            let task = ctail(&field(&v, &["task"]), 32);
            if provider.is_empty() && task.is_empty() && ok {
                done_row(tool)
            } else {
                (
                    "line.delegate_external_agent",
                    vec![("provider", provider), ("task", task)],
                )
            }
        }
        t if t.starts_with("terminal_") => {
            let sess = ctail(&field(&v, &["sessionId"]), 24);
            match t {
                "terminal_list" => ("line.terminal_list", vec![]),
                "terminal_open" => {
                    let open = ctail(&field(&v, &["name", "type"]), 32);
                    if open.is_empty() && ok {
                        done_row(tool)
                    } else {
                        ("line.terminal_open", vec![("name", open)])
                    }
                }
                "terminal_send" => {
                    let text = ctail(&field(&v, &["text"]), 40);
                    if text.is_empty() && ok {
                        done_row(tool)
                    } else {
                        ("line.terminal_send", vec![("text", text)])
                    }
                }
                "terminal_signal" => {
                    let sig = ctail(&field(&v, &["signal"]), 12);
                    if sig.is_empty() && ok {
                        done_row(tool)
                    } else {
                        (
                            "line.terminal_signal",
                            vec![("signal", sig), ("session", sess)],
                        )
                    }
                }
                "terminal_read" => {
                    if sess.is_empty() && ok {
                        done_row(tool)
                    } else {
                        ("line.terminal_read", vec![("session", sess)])
                    }
                }
                _ => {
                    if sess.is_empty() && ok {
                        done_row(tool)
                    } else {
                        ("line.terminal_close", vec![("session", sess)])
                    }
                }
            }
        }
        "run_code" => {
            let desc = ctail(&field(&v, &["description"]), 40);
            if desc.is_empty() && ok {
                done_row(tool)
            } else {
                ("line.run_code", vec![("desc", desc)])
            }
        }
        "present" => {
            let known = v.get("files").map(|x| x.is_array()).unwrap_or(false);
            let count = v
                .get("files")
                .and_then(|x| x.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            let shown = if known {
                count.to_string()
            } else if complete {
                "0".to_string()
            } else {
                unknown.clone()
            };
            ("line.present", vec![("n", shown)])
        }
        t if t.starts_with("document_") => {
            let doc_name = base_name(&field(&v, &["input"]));
            let doc_fmt = ctail(&field(&v, &["format"]), 8);
            match t {
                "document_create" => {
                    let create_name = base_name(&field(&v, &["path"]));
                    if create_name.is_empty() && ok {
                        done_row(tool)
                    } else {
                        (
                            "line.document_create",
                            vec![("fmt", doc_fmt), ("name", ctail(&create_name, 32))],
                        )
                    }
                }
                "document_convert" => {
                    if doc_name.is_empty() && ok {
                        done_row(tool)
                    } else {
                        (
                            "line.document_convert",
                            vec![("name", ctail(&doc_name, 32)), ("fmt", doc_fmt)],
                        )
                    }
                }
                "document_render" => {
                    if doc_name.is_empty() && ok {
                        done_row(tool)
                    } else {
                        (
                            "line.document_render",
                            vec![("name", ctail(&doc_name, 32))],
                        )
                    }
                }
                "document_recalculate" => {
                    if doc_name.is_empty() && ok {
                        done_row(tool)
                    } else {
                        (
                            "line.document_recalculate",
                            vec![("name", ctail(&doc_name, 32))],
                        )
                    }
                }
                _ => {
                    if doc_name.is_empty() && ok {
                        done_row(tool)
                    } else {
                        (
                            "line.document_read",
                            vec![("name", ctail(&doc_name, 32))],
                        )
                    }
                }
            }
        }
        t if t.starts_with("session_") => match t {
            "session_search" | "session_event_search" => {
                let q = ctail(&field(&v, &["query"]), 40);
                if q.is_empty() && ok {
                    done_row(tool)
                } else {
                    let key = if t == "session_search" {
                        "line.session_search"
                    } else {
                        "line.session_event_search"
                    };
                    (key, vec![("query", q)])
                }
            }
            "session_trace" => {
                let sess = ctail(&field(&v, &["session_id"]), 24);
                if sess.is_empty() && ok {
                    done_row(tool)
                } else {
                    ("line.session_trace", vec![("session", sess)])
                }
            }
            _ => {
                let seq = v
                    .get("seq")
                    .and_then(|x| {
                        if x.is_null() {
                            None
                        } else {
                            Some(
                                x.as_str()
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| x.to_string()),
                            )
                        }
                    })
                    .unwrap_or_default();
                let seq = ctail(&seq, 12);
                if seq.is_empty() && ok {
                    done_row(tool)
                } else {
                    let key = if t == "session_event_trace" {
                        "line.session_event_trace"
                    } else {
                        "line.session_event_read"
                    };
                    (key, vec![("seq", seq)])
                }
            }
        },
        "list_session" | "list_workspace" | "job_list" => {
            let key = match t.as_str() {
                "list_session" => "line.list_session",
                "list_workspace" => "line.list_workspace",
                _ => "line.job_list",
            };
            (key, vec![])
        }
        "job_output" | "job_kill" => {
            let id = ctail(&field(&v, &["job_id"]), 24);
            if id.is_empty() && ok {
                done_row(tool)
            } else {
                let key = if t == "job_output" {
                    "line.job_output"
                } else {
                    "line.job_kill"
                };
                (key, vec![("id", id)])
            }
        }
        "think" | "thinking" | "reason" | "reasoning" => ("line.think", vec![]),
        // v5.3.1: the MCP escape hatch, the git worktree and the sub-agent
        // control verbs each get their own row sentence.
        "mcp_invoke" => ("line.mcp_invoke", vec![]),
        "enter_worktree" => ("line.enter_worktree", vec![]),
        "exit_worktree" => ("line.exit_worktree", vec![]),
        "list_agents" => ("line.list_agents", vec![]),
        "send_message" => ("line.send_message", vec![]),
        "wait_agent" => ("line.wait_agent", vec![]),
        "interrupt_agent" => ("line.interrupt_agent", vec![]),
        _other => {
            // R24-B: "{}" is not an argument object, and an unknown tool with
            // no arguments at all says so instead of printing a JSON shell.
            //
            // v3.0.5 (B-15): the last resort used to be `head_line(args)`, the
            // first line of the RAW arguments - which is how a row ended up
            // printing `{"preview":"{\"content\":\"#!/usr/bin/env python3…`.
            // A row is a summary: take the first meaningful string that names
            // the call's subject, and if there is none say the parameters are
            // unavailable. Raw JSON belongs in the detail view, not the row.
            let summary = summarize_args_width(&v, extra);
            if summary.is_empty() {
                if ok {
                    done_row(tool)
                } else if from_preview {
                    ("line.unknown", vec![("args", String::new())])
                } else {
                    ("line.unknown.noparams", vec![])
                }
            } else {
                ("line.unknown", vec![("args", ctail(&summary, 60))])
            }
        }
    };

    // v3.0.9: a failed call did not complete. Its row names the call's OBJECT
    // (from the arguments only) plus the failure marker: no completion verb and
    // no count measured from the error text may survive into a failed row.
    // v3.0.10: a call whose parameters could not be read names the CALL, not
    // the class word — in every status. The GUI has done that since B-16; the
    // terminal still printed "Ran · parameters unavailable", which named no
    // tool at all, so one call had two sentences. The order of these arms IS
    // the sentence: "no parameters" is decided before the status is.
    let (key, vars, suppress_reason): (&str, Vec<(&str, String)>, bool) =
        if key.ends_with(".noparams") {
            let base = close_core::tool_text::table().template(lang, key).unwrap_or("");
            let tail = base.find(" · ").map(|i| &base[i..]).unwrap_or("");
            let obj = format!("{}{}", ctail(tool, 24), tail);
            ("line.obj", vec![("obj", obj)], true)
        } else if ok {
            (key, vars, false)
        } else {
            let obj = fail_object(lang, key, &vars);
            let obj = if obj.is_empty() { ctail(tool, 24) } else { obj };
            ("line.obj", vec![("obj", obj)], false)
        };

    let refs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let base = one_line(&close_core::tool_text::table().text(lang, key, &refs));
    if ok {
        if let Some(w) = width {
            return clip_tail_cols(&base, w);
        }
        // The GUI caps a row at 80 characters; the terminal caps it at its own
        // width. The cap belongs HERE, so both front ends print the same row.
        return ctail(&base, 80);
    }
    // A failed call says so on the SAME line: "<what happened> · failed: <reason>".
    // The marker is never cut off: the head is clipped to leave room for it.
    let reason = if suppress_reason {
        String::new()
    } else {
        result.map(|r| failure_reason(lang, r)).unwrap_or_default()
    };
    let marker = if reason.is_empty() {
        one_line(&close_core::tool_text::table().text(lang, "line.failed.bare", &[("line", "")]))
    } else {
        one_line(&close_core::tool_text::table().text(lang, 
            "line.failed",
            &[("line", ""), ("reason", &reason)],
        ))
    };
    let marker = marker.trim().to_string();
    let marker = if marker.is_empty() { "failed".to_string() } else { marker };
    if let Some(w) = width {
        let mw = cols_width(&marker);
        let head = clip_tail_cols(&base, w.saturating_sub(mw + 1).max(10));
        return clip_tail_cols(&format!("{head} {marker}"), w);
    }
    let head = ctail(&base, 80usize.saturating_sub(marker.chars().count() + 1).max(10));
    ctail(&format!("{head} {marker}"), 80)
}

/// v3.0.9: the object a FAILED row names — read from the arguments only, never
/// from the error text, and never a number measured from it. Mirrors the GUI's
/// `failureObject` so both front ends print one sentence.
fn fail_object(lang: &str, key: &str, vars: &[(&str, String)]) -> String {
    let get = |k: &str| {
        vars.iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    match key {
        "line.run" => get("cmd").to_string(),
        "line.read.plain" | "line.read.range" | "line.read.whole" | "line.edit"
        | "line.list" | "line.symbol" | "line.refs" | "line.help" | "line.skill"
        | "line.delete" | "line.agent.start" | "line.agent.done" => get("name").to_string(),
        "line.search" => get("pattern").to_string(),
        "line.web" => get("query").to_string(),
        "line.fetch" => get("host").to_string(),
        "line.advisor" => get("model").to_string(),
        "line.image" => get("prompt").to_string(),
        "line.ask" => get("q").to_string(),
        "line.workspace" => one_line(&format!("{} {}", get("action"), get("target"))),
        "line.task" => close_core::tool_text::table().template(lang, "line.obj.task").unwrap_or("").to_string(),
        "line.todo" => close_core::tool_text::table().template(lang, "line.obj.todo").unwrap_or("").to_string(),
        "line.think" => close_core::tool_text::table().template(lang, "line.think").unwrap_or("").to_string(),
        "line.unknown" => get("args").to_string(),
        "line.schedule_create" => get("title").to_string(),
        "line.schedule_view" | "line.schedule_edit" | "line.team_task_get" | "line.memory_delete" => {
            get("id").to_string()
        }
        "line.create_goal" | "line.ralph" => get("objective").to_string(),
        "line.update_goal" | "line.team_task_update" => {
            one_line(&format!("{} {}", get("id"), get("action")))
        }
        "line.team_task_create" => get("subject").to_string(),
        "line.workflow" => get("name").to_string(),
        "line.memory_write" => get("text").to_string(),
        "line.memory_search" => get("query").to_string(),
        "line.fork_agent" => get("task").to_string(),
        "line.delegate_external_agent" => get("provider").to_string(),
        _ => String::new(),
    }
}

/// The reason a failed call carries: the first line of the error, without its
/// "error:" prefix, clipped the way the GUI clips it.
fn failure_reason(lang: &str, result: &str) -> String {
    let first = result.split('\n').find(|l| !l.trim().is_empty()).unwrap_or("");
    let first = first.trim();
    // v3.1.1: an exec tool that failed by exiting non-zero prints
    // `exit_code=N\n…`; the row says the same "exit N" the GUI's live
    // failureReasonOf produces (and the shared table owns the words), never a
    // raw "exit_code=1" or an output amount.
    if let Some(rest) = first.strip_prefix("exit_code=") {
        if let Ok(code) = rest.trim().parse::<i32>() {
            let t = close_core::tool_text::table().text(lang, 
                "detail.exit.notime",
                &[("code", &code.to_string())],
            );
            if !t.is_empty() {
                return clip_tail(&t, 60);
            }
        }
    }
    let lower = first.to_ascii_lowercase();
    let stripped = if lower.starts_with("error:") { &first[6..] } else { first };
    clip_tail(stripped.trim(), 60)
}

fn edit_count_text(lang: &str, add: Option<usize>, del: Option<usize>) -> String {
    let signed = |v: Option<usize>, sign: &str| match v {
        Some(n) => format!("{sign}{n}"),
        None => "?".to_string(),
    };
    close_core::tool_text::table().text(lang, 
        "edit.count",
        &[("add", &signed(add, "+")), ("del", &signed(del, "-"))],
    )
}

fn arg_field(args: &str, key: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(args.trim()).ok()?;
    v.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
}

/// The first line of a value, capped. Kept for the templates that print a
/// MULTI-LINE argument the model wrote on purpose (a plan, a note) — never for
/// raw arguments: v3.0.5 (B-15) removed that use, because it printed JSON.
#[allow(dead_code)]
fn head_line(s: &str, max: usize) -> String {
    let line = s.lines().next().unwrap_or("");
    let mut out: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        out.push('…');
    }
    out
}


#[cfg(test)]
mod v311_preview_tests {
    use super::tool_row_text;

    fn screenshot_preview_complete() -> String {
        serde_json::json!({
            "preview": serde_json::json!({
                "append": true,
                "path": "/Users/me/Desktop/theo-town-web.html",
                "content": "…"
            }).to_string()
        })
        .to_string()
    }

    fn screenshot_preview_truncated() -> String {
        serde_json::json!({
            "preview": r#"{"append":true,"content":"/* ======== world data ======== */\nconst W=120,H=90,…"#
        })
        .to_string()
    }

    const SCREENSHOT_RESULT: &str =
        "wrote 18046 bytes to /Users/me/Desktop/theo-town-web.html (appended)";

    #[test]
    fn v311_screenshot_preview_keeps_the_file_name() {
        let args = screenshot_preview_complete();
        let row = tool_row_text("write_file", &args, true, Some(SCREENSHOT_RESULT));
        assert!(row.contains("theo-town-web.html"), "lost file name: {row:?}");
        assert!(!row.contains("parameters unavailable"), "success said parameters unavailable: {row:?}");
        assert!(row.starts_with("Edited "), "{row:?}");
    }

    #[test]
    fn v311_truncated_preview_success_takes_result_name_only() {
        let args = screenshot_preview_truncated();
        let row = tool_row_text("write_file", &args, true, Some(SCREENSHOT_RESULT));
        assert_eq!(row, "Edited theo-town-web.html ? ?");
        assert!(!row.contains("18046"), "took a number from the result: {row:?}");
        assert!(!row.contains("parameters unavailable"), "{row:?}");
    }

    #[test]
    fn v311_failed_exec_row_shows_exit_code_and_never_an_output_amount() {
        let row = tool_row_text(
            "run_shell",
            r#"{"command":"make"}"#,
            false,
            Some("exit_code=7\nstdout:\nline 1\nline 2\n[output truncated, original_length=1234]"),
        );
        assert_eq!(row, "make · failed: exit 7", "got: {row:?}");
        assert!(!row.contains("lines"), "failed row must not show a line count: {row:?}");
        assert!(!row.contains("1234"), "failed row must not show an output amount: {row:?}");
    }

    #[test]
    fn v311_failed_preview_remnant_keeps_3_0_9_rule() {
        let row = tool_row_text(
            "write_file",
            &screenshot_preview_complete(),
            false,
            Some("Error: permission denied"),
        );
        assert_eq!(row, "theo-town-web.html · failed: permission denied");
        assert!(!row.contains("Edited"), "{row:?}");
        assert!(!row.contains("parameters unavailable"), "{row:?}");

        let row2 = tool_row_text(
            "write_file",
            &screenshot_preview_truncated(),
            false,
            Some("Error: permission denied"),
        );
        assert_eq!(row2, "write_file · failed: permission denied");
    }

    #[test]
    fn v311_read_file_range_schema_and_zero_limit() {
        let cases = [
            (
                r#"{"path":"/tmp/a.txt","start_line":12,"end_line":40}"#,
                "Read file a.txt lines 12–40",
            ),
            (
                r#"{"path":"/tmp/a.txt","start_line":12}"#,
                "Read file a.txt lines 12–…",
            ),
            (
                r#"{"path":"/tmp/a.txt","end_line":40}"#,
                "Read file a.txt lines 1–40",
            ),
            (
                r#"{"path":"/tmp/a.txt","offset":12,"limit":29}"#,
                "Read file a.txt lines 12–40",
            ),
            (
                r#"{"path":"/tmp/a.txt","offset":0,"limit":0}"#,
                "Read file a.txt lines 0–0",
            ),
        ];
        for (args, expected) in cases {
            let row = tool_row_text("read_file", args, true, Some("hi"));
            assert_eq!(row, expected, "args={args}");
        }
    }

    #[test]
    fn v311_unknown_tool_summary_prefixes_and_order() {
        let cases = [
            (r#"{"command":"ls -la"}"#, "Tool $ ls -la"),
            (r#"{"cmd":"pwd"}"#, "Tool $ pwd"),
            (r#"{"path":"/tmp/a.py","command":"ls"}"#, "Tool $ ls"),
            (r#"{"code":"x = 1"}"#, "Tool code: x = 1"),
            (r#"{"pattern":"TODO"}"#, "Tool pattern: TODO"),
            (r#"{"query":"find thing"}"#, "Tool query: find thing"),
            (r#"{"goal":"ship it"}"#, "Tool ship it"),
            (r#"{"task":"do it"}"#, "Tool do it"),
            (r#"{"options":{"deep":true}}"#, "some_future_tool done"),
        ];
        for (args, expected) in cases {
            let row = tool_row_text("some_future_tool", args, true, None);
            assert_eq!(row, expected, "args={args}");
        }
    }

    #[test]
    fn v311_success_never_says_parameters_unavailable() {
        let names = &close_core::tools::BUILTIN_TOOL_NAMES;
        assert!(names.len() >= 40);
        for name in names {
            let row = tool_row_text(name, "{}", true, None);
            assert!(
                !row.contains("parameters unavailable"),
                "{name}: a successful call said parameters unavailable: {row:?}"
            );
            assert!(
                !row.contains("failed"),
                "{name}: a successful call was marked failed: {row:?}"
            );
        }
    }
}

#[cfg(test)]
mod v431_width_tests {
    use super::*;

    fn long_cmd_args() -> String {
        let cmd = "python3 -c \"import sys,json; data = json.load(open('/tmp/bili_schema.json')); print(data['data']['week']['stat']['play']); print(data['data']['week']['stat']['fans']); print(data['data']['week']['stat']['like']); print(data['data']['week']['stat']['share'])\" && echo TAIL_MARKER_END";
        serde_json::json!({ "command": cmd }).to_string()
    }

    #[test]
    fn row_truncation_follows_the_available_width() {
        let args = long_cmd_args();
        let w60 = tool_row_text_lang_width("en", "run_shell", &args, true, None, 60);
        let w120 = tool_row_text_lang_width("en", "run_shell", &args, true, None, 120);
        let w200 = tool_row_text_lang_width("en", "run_shell", &args, true, None, 200);
        for (row, w) in [(&w60, 60), (&w120, 120), (&w200, 200)] {
            assert!(cols_width(row) <= w, "row {row:?} is {} cols > {w}", cols_width(row));
            assert!(row.ends_with('…'), "long row must end with an ellipsis: {row:?}");
        }
        assert!(w200.chars().count() > w120.chars().count(), "{w200:?} vs {w120:?}");
        assert!(w120.chars().count() > w60.chars().count(), "{w120:?} vs {w60:?}");
        assert!(w200.contains("bili_schema.json"), "wide row shows more of the command: {w200:?}");
        assert!(!w60.contains("bili_schema.json"), "narrow row cuts earlier: {w60:?}");
    }

    #[test]
    fn wide_and_emoji_characters_stay_inside_the_column_budget() {
        let args = serde_json::json!({ "command": "\u{6a21}\u{578b}\u{540d}\u{79f0}\u{6d4b}\u{8bd5}\u{547d}\u{4ee4}\u{53c2}\u{6570}\u{56de}\u{663e}\u{1f600}\u{1f600}\u{1f600}\u{1f600} \u{7ed3}\u{5c3e}\u{5185}\u{5bb9}\u{6a21}\u{578b}\u{540d}\u{79f0}\u{6d4b}\u{8bd5}\u{547d}\u{4ee4}\u{53c2}\u{6570}\u{56de}\u{663e}\u{1f600}\u{1f600}\u{1f600}\u{1f600} \u{7ed3}\u{5c3e}\u{5185}\u{5bb9}\u{6a21}\u{578b}\u{540d}\u{79f0}\u{6d4b}\u{8bd5}\u{547d}\u{4ee4}\u{53c2}\u{6570}\u{56de}\u{663e}\u{1f600}\u{1f600}\u{1f600}\u{1f600} \u{7ed3}\u{5c3e}\u{5185}\u{5bb9}" }).to_string();
        for w in [24usize, 32, 48] {
            let row = tool_row_text_lang_width("zh", "run_shell", &args, true, None, w);
            assert!(cols_width(&row) <= w, "w={w} row={row:?} cols={}", cols_width(&row));
            assert!(row.ends_with('…'), "long wide row must be marked: {row:?}");
        }
        and_emoji_short_rows_are_not_cut();
    }

    fn and_emoji_short_rows_are_not_cut() {
        let args = serde_json::json!({ "command": "echo 😀" }).to_string();
        let row = tool_row_text_lang_width("zh", "run_shell", &args, true, None, 24);
        assert_eq!(cols_width(&row), cols_width(&row));
        assert!(!row.ends_with('…'), "short row unchanged: {row:?}");
    }

    #[test]
    fn width_80_matches_the_gui_parity_row() {
        let args = serde_json::json!({ "command": "make test" }).to_string();
        let legacy = tool_row_text_lang("en", "run_shell", &args, true, None);
        let adaptive = tool_row_text_lang_width("en", "run_shell", &args, true, None, 80);
        assert_eq!(legacy, adaptive);
        let long = long_cmd_args();
        let capped = tool_row_text_lang("en", "run_shell", &long, true, None);
        assert!(capped.chars().count() <= 80, "legacy/GUI row stays capped at 80: {capped:?}");
    }
}

