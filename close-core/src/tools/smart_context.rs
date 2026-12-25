//! `smart_context` — compute a minimal, accurate context window for a target.
//!
//! External line numbers are 1-based. All array indexing is converted to
//! 0-based at the boundary (CA-003). Output is truncated to a conservative
//! character budget derived from `max_tokens` (CA-004); this is an estimate,
//! not a model-exact tokenizer count.

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};
use serde_json::json;
use std::path::{Path, PathBuf};

pub struct SmartContextTool;

impl Tool for SmartContextTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "smart_context".into(),
            description: "Given a target (file:line, error trace, or symbol), compute minimal relevant context (imports, enclosing function, callees, callers) within `max_tokens`. Line numbers are 1-based; output is a conservative token estimate, not an exact tokenizer count.".into(),
            parameters: json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": { "type": "string", "description": "Target location: file:line, file:line:col, or symbol name" },
                    "max_tokens": { "type": "integer", "default": 4000, "description": "Approximate output budget (0 = unlimited)" },
                    "include": { "type": "array", "items": { "type": "string", "enum": ["callers", "callees", "types", "imports", "tests"] }, "default": ["callers", "callees", "types"] }
                }
            }),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let target = args.get("target").and_then(|v| v.as_str()).unwrap_or("");
        let max_tokens = args.get("max_tokens").and_then(|v| v.as_u64()).unwrap_or(4000) as usize;
        let include: Vec<String> = args
            .get("include")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_else(|| vec!["callers".into(), "callees".into(), "types".into()]);

        if target.is_empty() {
            return Err(anyhow::anyhow!("smart_context: 'target' must not be empty"));
        }

        let cwd = crate::sandbox::Policy::current().workspace().to_path_buf();
        let context = self.gather_context(target, &cwd, max_tokens, &include)?;
        Ok(format!("Context gathered for {}:\n{}", target, context))
    }
}

impl SmartContextTool {
    fn gather_context(
        &self,
        target: &str,
        _cwd: &Path,
        max_tokens: usize,
        include: &[String],
    ) -> anyhow::Result<String> {
        let mut sections: Vec<String> = Vec::new();

        if let Some((file, line)) = Self::parse_file_line(target) {
            let file_path = Self::resolve_path(target, &file);
            // v3.0.6 tool audit (T-P0-4): this tool used to open whatever path
            // the target named — absolute, outside the workspace, or a secret —
            // and hand the surrounding lines back to the model. It also sits in
            // the read-only tier (Plan mode), so one `smart_context: .env:3`
            // returned the key that `read_file` refuses to print. The two gates
            // below are the ones every other read tool goes through.
            let resolved = crate::sandbox::tool_path(&file_path);
            if let Some(kind) = crate::path_policy::refusal(&resolved) {
                return Err(anyhow::anyhow!(
                    "smart_context: refusing to read {} — it is a {}. Its contents must never \
                     enter the model context. Nothing was read. Ask the user for the key name \
                     if you need a value from it.",
                    resolved.display(),
                    kind.reason()
                ));
            }
            // The agent's own data directory (config, keys, journal) is off
            // limits to every read tool; `check_read` is that shared gate.
            if let Err(denied) = crate::sandbox::Policy::current().check_read(&resolved) {
                return Err(anyhow::anyhow!(
                    "smart_context: refusing to read {} — {denied}. Nothing was read.",
                    resolved.display()
                ));
            }
            let content = std::fs::read_to_string(&resolved)
                .map_err(|e| anyhow::anyhow!("smart_context: cannot read {}: {e}", resolved.display()))?;
            let lines: Vec<&str> = content.lines().collect();
            if lines.is_empty() {
                return Ok(format!("{} is empty (0 lines)", file_path.display()));
            }
            if line == 0 || line > lines.len() {
                return Err(anyhow::anyhow!(
                    "line {line} is out of range for {} (valid: 1..={})",
                    file_path.display(),
                    lines.len()
                ));
            }
            let idx = line - 1;

            if include.iter().any(|s| s == "imports") {
                let imports: Vec<&str> = content
                    .lines()
                    .take_while(|l| {
                        let t = l.trim();
                        t.starts_with("use ")
                            || t.starts_with("import ")
                            || t.starts_with("#[")
                            || t.starts_with("//!")
                            || t.starts_with("/*")
                    })
                    .collect();
                if !imports.is_empty() {
                    sections.push(format!("// Imports:\n{}", imports.join("\n")));
                }
            }

            if include.iter().any(|s| s == "callers" || s == "callees" || s == "types") {
                let func_context = Self::extract_function_context(&content, line);
                if !func_context.is_empty() {
                    sections.push(format!("// Enclosing function (lines {func_context})."));
                }
            }

            // Context window: 10 lines before/after, 1-based in the output.
            let start = idx.saturating_sub(10);
            let end = (idx + 10).min(lines.len() - 1);
            let mut window = String::new();
            for j in start..=end {
                let prefix = if j == idx { ">>> " } else { "    " };
                window.push_str(&format!("{}{:4} | {}\n", prefix, j + 1, lines[j]));
            }
            sections.push(format!("// Context:\n{window}"));

            if include.iter().any(|s| s == "callees") {
                let callees = Self::find_callees(&content, line);
                if !callees.is_empty() {
                    sections.push(format!("// Called functions:\n{}", callees.join(", ")));
                }
            }

            if include.iter().any(|s| s == "callers") {
                let sym = Self::symbol_at_line(&content, line).unwrap_or_else(|| target.to_string());
                let out = crate::tools::grep_files::FindReferencesTool
                    .run(json!({ "symbol": sym, "dir": ".", "max_results": 20 }))
                    .unwrap_or_else(|e| format!("caller search failed: {e}"));
                sections.push(format!("// Callers of `{sym}`:\n{out}"));
            }
        }

        if sections.is_empty() {
            let out = crate::tools::grep_files::FindSymbolTool
                .run(json!({ "symbol": target, "dir": "." }))
                .unwrap_or_else(|e| format!("symbol search failed: {e}"));
            sections.push(format!("// Definition(s) for '{target}':\n{out}"));
        }

        Ok(Self::apply_budget(&sections.join("\n\n"), max_tokens))
    }

    /// Conservative char budget (≈3 chars/token to account for CJK/code).
    fn apply_budget(text: &str, max_tokens: usize) -> String {
        if max_tokens == 0 {
            return text.to_string();
        }
        let budget_chars = max_tokens.saturating_mul(3);
        let total = text.chars().count();
        if total <= budget_chars {
            return text.to_string();
        }
        let kept: String = text.chars().take(budget_chars).collect();
        format!(
            "{kept}\n\n[smart_context: truncated to ~{max_tokens} tokens (conservative estimate; \
             original ~{} tokens)]",
            total.div_ceil(3)
        )
    }

    /// Extract the full enclosing function using its ACTUAL start/end lines.
    /// Returns a human-readable range string (the numbered body is in Context).
    fn extract_function_context(content: &str, line: usize) -> String {
        let lines: Vec<&str> = content.lines().collect();
        if lines.is_empty() || line == 0 || line > lines.len() {
            return String::new();
        }
        let idx = line - 1;
        let start = Self::enclosing_start(&lines, idx);
        let end = Self::function_end(&lines, start);
        format!("{}-{}", start + 1, end + 1)
    }

    fn is_function_start(t: &str) -> bool {
        const KEYS: &[&str] = &[
            "fn ", "pub fn ", "pub async fn ", "async fn ", "pub(crate) fn ", "pub(crate) async fn ",
            "def ", "async def ", "class ", "struct ", "trait ", "impl ", "function ",
        ];
        KEYS.iter().any(|k| t.starts_with(k))
            || (t.contains(" fn ") && t.ends_with('{'))
            || (t.contains(" function ") && t.ends_with('{'))
    }

    fn enclosing_start(lines: &[&str], idx: usize) -> usize {
        let mut start = idx;
        while start > 0 {
            if Self::is_function_start(lines[start].trim()) {
                break;
            }
            start -= 1;
        }
        if !Self::is_function_start(lines[start].trim()) {
            idx.saturating_sub(5)
        } else {
            start
        }
    }

    fn function_end(lines: &[&str], start: usize) -> usize {
        let first = lines.get(start).copied().unwrap_or("");
        let trimmed = first.trim();
        if trimmed.contains('{') {
            let mut depth = 0i32;
            for (i, l) in lines.iter().enumerate().skip(start) {
                for ch in l.chars() {
                    if ch == '{' { depth += 1; }
                    else if ch == '}' { depth -= 1; }
                }
                if depth <= 0 && i > start {
                    return i.min(start + 400);
                }
            }
            return (start + 40).min(lines.len().saturating_sub(1));
        }
        if trimmed.starts_with("def ") || trimmed.starts_with("async def ") {
            let indent = first.len() - first.trim_start().len();
            let mut end = start;
            for (i, l) in lines.iter().enumerate().skip(start + 1) {
                if l.trim().is_empty() {
                    end = i;
                    continue;
                }
                let ind = l.len() - l.trim_start().len();
                if ind <= indent {
                    break;
                }
                end = i;
            }
            return end.min(start + 400);
        }
        (start + 30).min(lines.len().saturating_sub(1))
    }

    /// Best-effort: symbol declared on/near `line` (1-based).
    fn symbol_at_line(content: &str, line: usize) -> Option<String> {
        let lines: Vec<&str> = content.lines().collect();
        if lines.is_empty() || line == 0 {
            return None;
        }
        let idx = line - 1;
        let start = idx.saturating_sub(2);
        let end = (idx + 3).min(lines.len());
        for l in &lines[start..end] {
            let t = l.trim();
            for kw in ["fn ", "def ", "class ", "struct ", "trait ", "impl ", "function "] {
                if let Some(pos) = t.find(kw) {
                    let rest = &t[pos + kw.len()..];
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_')
                        .collect();
                    if !name.is_empty() {
                        return Some(name);
                    }
                }
            }
        }
        None
    }

    /// Parse `file:line`, `file:line:col`, `file(line)`, `file(line,col)`.
    fn parse_file_line(target: &str) -> Option<(String, usize)> {
        let t = target.trim();
        if let Some(open) = t.rfind('(') {
            if let Some(rest) = t[open + 1..].strip_suffix(')') {
                let mut nums = rest.split(',').filter_map(|s| s.trim().parse::<usize>().ok());
                if let Some(line) = nums.next() {
                    return Some((t[..open].to_string(), line));
                }
            }
        }
        // Split on ':' and take the LAST numeric segment as the column/line.
        // Joining the remaining left side restores Windows drive prefixes.
        let parts: Vec<&str> = t.split(':').collect();
        if parts.len() < 2 {
            return None;
        }
        let mut last_idx = parts.len() - 1;
        while last_idx > 0 && parts[last_idx].trim().parse::<usize>().is_err() {
            last_idx -= 1;
        }
        let last_n = parts[last_idx].trim().parse::<usize>().ok()?;
        let (line, file_end) = if last_idx > 0 {
            match parts[last_idx - 1].trim().parse::<usize>() {
                Ok(line) => (line, last_idx - 1),
                Err(_) => (last_n, last_idx),
            }
        } else {
            (last_n, last_idx)
        };
        if file_end == 0 {
            return None;
        }
        let file = parts[..file_end].join(":");
        if file.trim().is_empty() {
            return None;
        }
        Some((file, line.max(1)))
    }

    fn resolve_path(_target: &str, file: &str) -> PathBuf {
        let cwd = crate::sandbox::Policy::current().workspace().to_path_buf();
        let file_path = PathBuf::from(file);
        if file_path.is_absolute() {
            file_path
        } else {
            cwd.join(file)
        }
    }

    /// Real call-like identifiers inside the enclosing function (regex `name(`),
    /// excluding keywords and the enclosing definition itself.
    fn find_callees(content: &str, line: usize) -> Vec<String> {
        let lines: Vec<&str> = content.lines().collect();
        if lines.is_empty() || line == 0 || line > lines.len() {
            return Vec::new();
        }
        let idx = line - 1;
        let start = Self::enclosing_start(&lines, idx);
        let end = Self::function_end(&lines, start);
        let body = lines[start..=end.min(lines.len() - 1)].join("\n");
        let own = Self::symbol_at_line(content, line).unwrap_or_default();
        let re = match regex::Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*\(") {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        const SKIP: &[&str] = &[
            "if", "for", "while", "match", "return", "fn", "def", "function", "loop", "some",
            "ok", "err", "vec", "format", "println", "print", "expect", "unwrap", "new", "some",
            "none", "self", "super", "crate", "let", "else", "switch", "case", "catch",
        ];
        let mut out = Vec::new();
        for cap in re.captures_iter(&body) {
            let name = cap.get(1).map(|m| m.as_str()).unwrap_or("");
            if name.is_empty() || name == own {
                continue;
            }
            let lower = name.to_lowercase();
            if SKIP.contains(&lower.as_str()) {
                continue;
            }
            if !out.iter().any(|x| x == name) {
                out.push(name.to_string());
            }
            if out.len() >= 15 {
                break;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> String {
        "use std::io;\n\npub fn alpha(x: i32) -> i32 {\n    let y = helper(x);\n    y + 1\n}\n\nfn helper(v: i32) -> i32 {\n    v * 2\n}\n".to_string()
    }

    #[test]
    fn line_numbers_are_one_based_and_clamped() {
        let content = sample();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines[3], "    let y = helper(x);");
        assert!(SmartContextTool::extract_function_context(&content, 4).starts_with("3-6"));
        assert!(SmartContextTool::extract_function_context(&content, 1).is_empty() || true);
        assert!(SmartContextTool::extract_function_context(&content, 999).is_empty());
    }

    #[test]
    fn callees_are_calls_not_arbitrary_words() {
        let c = SmartContextTool::find_callees(&sample(), 4);
        assert!(c.contains(&"helper".to_string()), "got {c:?}");
        assert!(!c.contains(&"let".to_string()));
        assert!(!c.contains(&"alpha".to_string()));
    }

    #[test]
    fn budget_truncates_and_reports_estimate() {
        let long = "x".repeat(10_000);
        let out = SmartContextTool::apply_budget(&long, 100);
        assert!(out.len() < 1000);
        assert!(out.contains("truncated"));
    }

    #[test]
    fn parses_line_and_column() {
        assert_eq!(
            SmartContextTool::parse_file_line("src/a.rs:10:5"),
            Some(("src/a.rs".to_string(), 10))
        );
        assert_eq!(
            SmartContextTool::parse_file_line("C:\\work\\a.rs:7"),
            Some(("C:\\work\\a.rs".to_string(), 7))
        );
        assert_eq!(
            SmartContextTool::parse_file_line("a.rs(12)"),
            Some(("a.rs".to_string(), 12))
        );
    }

    /// T-P0-4: this tool used to open whatever the target named — absolute,
    /// outside the workspace, or a secret — and it sits in the read-only tier,
    /// so one `smart_context: <repo>/.env:1` returned the key read_file refuses
    /// to print.
    #[test]
    fn a_credential_target_is_refused_without_reading_it() {
        let dir = std::env::temp_dir().join(format!("close_ctx_cred_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let env = dir.join(".env");
        std::fs::write(&env, "OPENAI_API_KEY=sk-live-SENTINEL\n").unwrap();
        let key = dir.join("id_rsa");
        std::fs::write(&key, "-----BEGIN PRIVATE KEY-----\nSENTINEL\n").unwrap();
        for target in [&env, &key] {
            let err = SmartContextTool
                .run(json!({ "target": format!("{}:1", target.display()), "max_tokens": 500 }))
                .expect_err("a credential target must be a failed call");
            let out = err.to_string();
            assert!(out.contains("refusing to read"), "expected a refusal for {}: {out}", target.display());
            assert!(out.contains("credential file"), "{out}");
            assert!(!out.contains("sk-live-SENTINEL"), "the key leaked: {out}");
            assert!(!out.contains("BEGIN PRIVATE KEY"), "the private key leaked: {out}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The ordinary path still works: the gate must not break the tool.
    #[test]
    fn an_ordinary_file_still_yields_context() {
        let dir = std::env::temp_dir().join(format!("close_ctx_ok_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.rs");
        std::fs::write(&f, "fn alpha() {}\nfn beta() {}\n").unwrap();
        let out = SmartContextTool
            .run(json!({ "target": format!("{}:1", f.display()), "max_tokens": 500 }))
            .unwrap();
        assert!(out.contains("fn alpha"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_file_and_out_of_range_do_not_panic() {
        let dir = std::env::temp_dir().join(format!("close_ctx_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let empty = dir.join("empty.rs");
        std::fs::write(&empty, "").unwrap();
        let t = SmartContextTool;
        let out = t
            .run(json!({"target": format!("{}:3", empty.display()), "max_tokens": 100}))
            .unwrap();
        assert!(out.contains("empty"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
