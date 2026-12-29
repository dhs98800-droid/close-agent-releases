//! v5.0.0 — small helpers for activity blocks (live activity, path/module
//! derivation, patch/edit counts). Split out so activity.rs stays <= 400 lines.

use super::{act_text, classify, Class, FileStat, LiveActivity};

/// Describe the live activity for a tool that just started.
pub fn describe_live(tool: &str, args: &str) -> LiveActivity {
    let class = classify(tool);
    if class == Class::Think { return LiveActivity::new("think", ""); }
    let raw = match class {
        Class::Edit => first_arg(args, &["path", "file_path", "target", "file"]),
        Class::Read => first_arg(args, &["path", "file_path", "file", "target"]),
        Class::Run => first_arg(args, &["command", "cmd"]),
        Class::Search => first_arg(args, &["pattern", "query", "path", "glob", "url"]),
        Class::Agent => first_arg(args, &["title", "task", "goal", "description"]),
        _ => String::new(),
    };
    let target = match class {
        Class::Edit | Class::Read => {
            let name = base_name(&raw);
            if name.is_empty() { tool.to_string() } else { name }
        }
        Class::Run | Class::Search => {
            let line = raw.lines().next().unwrap_or("").trim();
            if line.is_empty() { tool.to_string() } else { clip_chars(line, if class == Class::Run { 40 } else { 40 }) }
        }
        Class::Agent => {
            let line = raw.lines().next().unwrap_or("").trim();
            if line.is_empty() { tool.to_string() } else { clip_chars(line, 30) }
        }
        _ => tool.to_string(),
    };
    let kind = match class {
        Class::Edit => "edit", Class::Read => "read", Class::Run => "run",
        Class::Search => "search", Class::Agent => "agent", _ => "tool",
    };
    LiveActivity::new(kind, &target)
}

fn first_arg(args: &str, keys: &[&str]) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(args.trim()) else { return String::new(); };
    for k in keys {
        if let Some(s) = v.get(*k).and_then(|x| x.as_str()) {
            if !s.trim().is_empty() { return s.trim().to_string(); }
        }
    }
    String::new()
}

pub(super) fn paths_from_args(tool: &str, args: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(args.trim()) else { return Vec::new(); };
    let mut out: Vec<String> = Vec::new();
    for key in ["path", "file_path", "target", "file"] {
        if let Some(s) = v.get(key).and_then(|x| x.as_str()) {
            if !s.trim().is_empty() { out.push(s.trim().to_string()); }
        }
    }
    for key in ["files", "paths"] {
        if let Some(arr) = v.get(key).and_then(|x| x.as_array()) {
            for it in arr {
                let s = it.as_str().or_else(|| it.get("path").and_then(|x| x.as_str()));
                if let Some(s) = s { if !s.trim().is_empty() { out.push(s.trim().to_string()); } }
            }
        }
    }
    if let Some(arr) = v.get("edits").and_then(|x| x.as_array()) {
        for it in arr {
            if let Some(s) = it.get("path").and_then(|x| x.as_str()) {
                if !s.trim().is_empty() { out.push(s.trim().to_string()); }
            }
        }
    }
    if matches!(classify(tool), Class::Edit) {
        for body_key in ["patch", "diff", "input", "content", "new_content"] {
            if let Some(body) = v.get(body_key).and_then(|x| x.as_str()) {
                for line in body.lines() {
                    let t = line.trim();
                    if let Some(rest) = t.strip_prefix("*** Update File:").or_else(|| t.strip_prefix("*** Add File:")).or_else(|| t.strip_prefix("*** Delete File:")) {
                        let p = rest.trim();
                        if !p.is_empty() { out.push(p.to_string()); }
                    } else if let Some(rest) = t.strip_prefix("+++ b/").or_else(|| t.strip_prefix("+++ ")) {
                        let p = rest.trim();
                        if !p.is_empty() && p != "/dev/null" { out.push(p.to_string()); }
                    }
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

pub(super) fn edit_counts(args: &str) -> (usize, usize) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(args.trim()) else { return (0, 0); };
    for key in ["diff", "patch", "input"] {
        if let Some(body) = v.get(key).and_then(|x| x.as_str()) {
            let mut add = 0usize; let mut del = 0usize;
            for line in body.lines() {
                if line.starts_with('+') && !line.starts_with("+++") { add += 1; }
                else if line.starts_with('-') && !line.starts_with("---") { del += 1; }
            }
            if add > 0 || del > 0 { return (add, del); }
        }
    }
    for key in ["content", "new_content"] {
        if let Some(body) = v.get(key).and_then(|x| x.as_str()) { return (body.lines().count(), 0); }
    }
    (0, 0)
}

pub(super) fn fallback_target(tool: &str, args: &str) -> String {
    let p = first_arg(args, &["path", "file_path", "file", "command", "cmd", "pattern", "query"]);
    if p.is_empty() { tool.to_string() } else { base_name(&p) }
}

pub fn base_name(path: &str) -> String {
    let s = path.trim().trim_end_matches(['/', '\\']);
    s.rsplit(['/', '\\']).next().unwrap_or(s).to_string()
}

fn clip_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max { return s.to_string(); }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Module name derived from a touched path (first segment, "(root)"/"(external)").
pub fn module_of(path: &str) -> String {
    let p = path.trim();
    if p.is_empty() { return "(root)".to_string(); }
    let rel = if let Ok(cwd) = std::env::current_dir() {
        let cwd = cwd.to_string_lossy().to_string();
        if let Some(r) = p.strip_prefix(&cwd) { r.trim_start_matches(['/', '\\']).to_string() }
        else if p.starts_with('/') { return "(external)".to_string(); }
        else { p.to_string() }
    } else { p.to_string() };
    let parts: Vec<&str> = rel.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    if parts.len() <= 1 { "(root)".to_string() }
    else if parts[0] == "crates" && parts.len() > 2 { format!("{}/{}", parts[0], parts[1]) }
    else { parts[0].to_string() }
}

/// Format one edited-file row: "{name} +{add} -{del}".
pub fn file_edit_line(path: &str, st: &FileStat) -> String {
    act_text("act.item.file", &[("name", path.trim()), ("add", &format!("+{}", st.add)), ("del", &format!("-{}", st.del))])
}

/// Format one module row: "{name} · {n} files".
pub fn module_line(name: &str, n: usize) -> String {
    act_text("act.item.module", &[("name", name), ("n", &n.to_string())])
}
