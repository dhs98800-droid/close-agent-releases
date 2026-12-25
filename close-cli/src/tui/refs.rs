//! @file reference expansion — anchored, deterministic and policy-gated.
//!
//! v1.0.104 (audit C-06): the previous implementation split the whole message
//! on every character that is not alphanumeric/`_`/`.`/`/`/`-`, so
//! `user@example.com` produced the token `example.com` and the `@property`
//! decorator of a Python snippet produced the token `property`. Every token
//! was then matched with a case-insensitive *substring* search over a
//! directory walk whose order is not stable, so the same `@config` could
//! resolve to different files on different runs. The winner was read with
//! `read_to_string` and inlined without a path-policy check and without any
//! size cap, and a binary file silently left the token in place.
//!
//! The rules implemented here:
//!
//! 1. a reference is anchored at a word boundary — the `@` must follow
//!    start-of-text or a non-identifier character — and the token must look
//!    like a path (it carries a separator, a known file extension, or it is
//!    the exact basename of a candidate file). A bare word such as
//!    `property` or `example` is not a reference;
//! 2. resolution is ranked and deterministic: exact path, then exact
//!    basename, then path suffix; every group is sorted lexicographically and
//!    the first entry wins, so the outcome never depends on the walk order;
//! 3. every resolved path goes through `close_core::path_policy` and
//!    `close_core::safety` before it is read;
//! 4. the number of file-content bytes inlined into one message is capped at
//!    64 KiB;
//! 5. a binary target is reported instead of being silently dropped.

use std::path::{Path, PathBuf};

/// Maximum number of file-content bytes inlined into ONE message.
const MAX_TOTAL_INJECTED_BYTES: usize = 64 * 1024;

/// Extensions that make a bare `@token` look like a path.
const PATH_EXTENSIONS: &[&str] = &[
    "rs", "py", "txt", "md", "toml", "json", "js", "ts", "sh", "yaml", "yml",
    "cfg", "ini", "html", "css",
];

/// Recursively list file paths under a base dir (cheap, bounded).
///
/// The list is sorted: callers must never depend on the (unordered) walk.
pub fn fuzzy_find_files(base: &str) -> Vec<String> {
    const MAX_FILES: usize = 500;
    const MAX_DEPTH: usize = 4;
    let mut files = Vec::new();
    let mut stack = vec![PathBuf::from(base)];
    let mut depth = 0;
    while let Some(dir) = stack.pop() {
        if files.len() >= MAX_FILES {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                if name.starts_with('.') || name == "target" || name == "node_modules" {
                    continue;
                }
                if depth < MAX_DEPTH {
                    stack.push(path);
                }
            } else if path.is_file() {
                if let Ok(p) = path.canonicalize() {
                    files.push(p.to_string_lossy().to_string());
                }
            }
        }
        depth += 1;
    }
    files.sort();
    files
}

/// One anchored `@token` occurrence in the message.
struct Ref {
    /// Byte offset of the `@`.
    start: usize,
    /// Byte offset just past the token.
    end: usize,
    /// The token, without the `@`.
    token: String,
}

/// A file a token may resolve to.
struct Candidate {
    /// Canonical absolute path.
    path: String,
    /// Path relative to the base dir (`/` separated).
    rel: String,
    /// File name.
    base_name: String,
}

/// Case-insensitive comparison (Unicode aware).
fn eq_ci(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Characters that continue an identifier — a `@` right after one of them is
/// part of a word (`user@example.com`), not a reference.
fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Characters a reference token may contain.
fn is_token_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '.' || c == '-' || c == '/' || c == '\\'
}

/// Normalize a token for comparison: `\` is a separator, `./` is noise.
fn norm_token(token: &str) -> String {
    token.replace('\\', "/").trim_start_matches("./").to_string()
}

/// Collect the anchored `@token` occurrences of `msg`.
///
/// A token only starts at an `@` that follows start-of-text or a
/// non-identifier character, so `user@example.com` yields no reference at
/// all.
fn find_refs(msg: &str) -> Vec<Ref> {
    let chars: Vec<(usize, char)> = msg.char_indices().collect();
    let mut refs = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].1 != '@' {
            i += 1;
            continue;
        }
        if i > 0 && is_ident_char(chars[i - 1].1) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < chars.len() && is_token_char(chars[j].1) {
            j += 1;
        }
        if j > i + 1 {
            let start = chars[i].0;
            let end = if j < chars.len() { chars[j].0 } else { msg.len() };
            refs.push(Ref { start, end, token: msg[start + 1..end].to_string() });
            i = j;
        } else {
            i += 1;
        }
    }
    refs
}

/// Build the candidate list (absolute path, path relative to `base`, name).
fn collect_candidates(base: &str, files: &[String]) -> Vec<Candidate> {
    let base_canon = std::fs::canonicalize(base).unwrap_or_else(|_| PathBuf::from(base));
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        let p = Path::new(f);
        let rel = p
            .strip_prefix(&base_canon)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| f.replace('\\', "/"));
        let base_name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        out.push(Candidate { path: f.clone(), rel, base_name });
    }
    out
}

/// Does the token look like a path rather than a bare word?
///
/// It must carry a separator, a known file extension, or be the exact
/// basename of a candidate file. `@property` and `@example` are bare words.
fn looks_like_path(token: &str, candidates: &[Candidate]) -> bool {
    if token.contains('/') || token.contains('\\') {
        return true;
    }
    if let Some(ext) = Path::new(token).extension().and_then(|e| e.to_str()) {
        if PATH_EXTENSIONS.contains(&ext.to_lowercase().as_str()) {
            return true;
        }
    }
    candidates.iter().any(|c| eq_ci(&c.base_name, token))
}

/// True when `path` ends with `suffix` at a path-component boundary.
fn ends_with_component(path: &str, suffix: &str) -> bool {
    if suffix.is_empty() || !path.ends_with(suffix) {
        return false;
    }
    let cut = path.len() - suffix.len();
    cut == 0 || path.as_bytes()[cut - 1] == b'/'
}

/// Resolve a token to a candidate file, deterministically.
///
/// Ranking: exact path match, then exact basename match, then suffix match on
/// the path. Every group is sorted lexicographically and the first entry
/// wins, so the result never depends on the directory-walk order.
fn resolve<'a>(token: &str, candidates: &'a [Candidate]) -> Option<&'a Candidate> {
    let tok = norm_token(token);
    if tok.is_empty() {
        return None;
    }
    let tok_l = tok.to_lowercase();
    let mut exact_path: Vec<&Candidate> = Vec::new();
    let mut exact_base: Vec<&Candidate> = Vec::new();
    let mut suffix: Vec<&Candidate> = Vec::new();
    for c in candidates {
        let rel_l = c.rel.to_lowercase();
        let abs_l = c.path.replace('\\', "/").to_lowercase();
        if rel_l == tok_l || abs_l == tok_l {
            exact_path.push(c);
        } else if eq_ci(&c.base_name, &tok) {
            exact_base.push(c);
        } else if ends_with_component(&abs_l, &tok_l) {
            suffix.push(c);
        }
    }
    exact_path.sort_by(|a, b| a.path.cmp(&b.path));
    exact_base.sort_by(|a, b| a.path.cmp(&b.path));
    suffix.sort_by(|a, b| a.path.cmp(&b.path));
    exact_path
        .first()
        .copied()
        .or_else(|| exact_base.first().copied())
        .or_else(|| suffix.first().copied())
}

/// Policy gate for a resolved path.
///
/// Same pattern as `close_core::tools::read_file`: `path_policy` refuses
/// system directories and credential files, `safety` refuses Close's own data
/// area (journal / trash / database).
fn policy_refusal(path: &Path) -> Option<String> {
    if let Some(r) = close_core::path_policy::refusal(path) {
        return Some(r.reason().to_string());
    }
    let args = serde_json::json!({ "path": path.to_string_lossy() });
    let (level, rule) = close_core::safety::classify_with_rule("read_file", &args, "");
    if level == close_core::safety::RiskLevel::Blocked {
        return Some(format!(
            "protected Close data area ({})",
            rule.unwrap_or_else(|| close_core::safety::RULE_CLOSE_DATA.to_string())
        ));
    }
    None
}

/// Heuristic: does the byte buffer look binary?
fn is_binary(bytes: &[u8]) -> bool {
    let probe = &bytes[..bytes.len().min(512)];
    if probe.is_empty() {
        return false;
    }
    if probe.contains(&0) {
        return true;
    }
    if probe.starts_with(&[0x89, b'P', b'N', b'G']) || probe.starts_with(&[0xFF, b'D', b'8']) {
        return true;
    }
    std::str::from_utf8(bytes).is_err()
}

/// Expand `@token` occurrences in `msg` into inline file content.
///
/// A token is a reference only when it is anchored at a word boundary and
/// looks like a path. It resolves deterministically (exact path, exact
/// basename, path suffix), goes through the path-policy layer, and the total
/// inlined size of one message is capped at 64 KiB.
/// Returns (expanded, injected_count).
pub fn expand_refs(msg: &str, base: &str, max_chars: usize) -> (String, usize) {
    if !msg.contains('@') {
        return (msg.to_string(), 0);
    }
    let files = fuzzy_find_files(base);
    let candidates = collect_candidates(base, &files);
    let refs = find_refs(msg);
    if refs.is_empty() {
        return (msg.to_string(), 0);
    }

    let mut out = String::with_capacity(msg.len());
    let mut last = 0usize;
    let mut injected = 0usize;
    let mut injected_bytes = 0usize;
    let mut capped = false;

    for r in &refs {
        // Not a path-shaped token, or nothing matches it: leave it alone.
        if !looks_like_path(&r.token, &candidates) {
            out.push_str(&msg[last..r.end]);
            last = r.end;
            continue;
        }
        let Some(c) = resolve(&r.token, &candidates) else {
            out.push_str(&msg[last..r.end]);
            last = r.end;
            continue;
        };

        if let Some(reason) = policy_refusal(Path::new(&c.path)) {
            out.push_str(&msg[last..r.start]);
            out.push_str(&format!("\n[file: {} was not inlined — {}]\n", c.path, reason));
            last = r.end;
            continue;
        }

        let bytes = match std::fs::read(&c.path) {
            Ok(b) => b,
            Err(e) => {
                out.push_str(&msg[last..r.start]);
                out.push_str(&format!(
                    "\n[file: {} could not be read and was not inlined: {}]\n",
                    c.path, e
                ));
                last = r.end;
                continue;
            }
        };

        if is_binary(&bytes) {
            out.push_str(&msg[last..r.start]);
            out.push_str(&format!("\n[file: {} is binary and was not inlined]\n", c.path));
            last = r.end;
            continue;
        }

        let content = String::from_utf8_lossy(&bytes).into_owned();
        let preview: String = content.chars().take(max_chars).collect();
        if injected_bytes + preview.len() > MAX_TOTAL_INJECTED_BYTES {
            capped = true;
            break;
        }
        injected_bytes += preview.len();
        injected += 1;
        out.push_str(&msg[last..r.start]);
        out.push_str(&format!("\n[file: {}]\n{}\n[/file]", c.path, preview));
        last = r.end;
    }

    out.push_str(&msg[last..]);
    if capped {
        out.push_str(
            "\n[note: the remaining @file references were skipped — the 64 KiB inline size cap was reached]",
        );
    }
    (out, injected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A fresh temp directory for one test (same idiom as the other tests in
    /// this file: `std::env::temp_dir()` plus a per-test tag).
    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("close_refs_{tag}_{}_{}", std::process::id(), nanos));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The path of the file the expansion inlined.
    fn injected_path(out: &str) -> String {
        out.split("[file: ")
            .nth(1)
            .and_then(|s| s.split(']').next())
            .unwrap_or("")
            .to_string()
    }

    /// The name of Close's own protected journal directory, taken from the
    /// core crate so the test mirrors the real layout.
    fn protected_dir_name() -> String {
        close_core::paths::journal_root()
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    #[test]
    fn finds_files_recursively() {
        let dir = std::env::temp_dir().join(format!("close_refs_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let mut f = std::fs::File::create(dir.join("notes.txt")).unwrap();
        writeln!(f, "hello").unwrap();
        let mut g = std::fs::File::create(dir.join("sub").join("deep.rs")).unwrap();
        writeln!(g, "fn main(){{}}").unwrap();
        drop(f); drop(g);

        let files = fuzzy_find_files(&dir.to_string_lossy());
        assert!(files.iter().any(|p| p.ends_with("notes.txt")));
        assert!(files.iter().any(|p| p.ends_with("deep.rs")));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn no_at_returns_unchanged() {
        assert_eq!(expand_refs("hi there", ".", 100).0, "hi there");
    }

    #[test]
    fn injects_file_content() {
        // v1.0.104 (audit C-06): a bare word is no longer a reference — the
        // token must be the exact basename (or a path) of a candidate file.
        let dir = std::env::temp_dir().join(format!("close_refs2_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut f = std::fs::File::create(dir.join("config.txt")).unwrap();
        writeln!(f, "secret_value=42").unwrap();
        drop(f);

        let msg = "read @config.txt".to_string();
        let (out, n) = expand_refs(&msg, &dir.to_string_lossy(), 1000);
        assert_eq!(n, 1);
        assert!(out.contains("secret_value=42"), "content not injected: {out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unmatched_token_leaves_unchanged() {
        let (out, n) = expand_refs("check @nonexistent_xyz", ".", 1000);
        assert_eq!(n, 0);
        assert!(out.contains("@nonexistent_xyz"));
    }

    #[test]
    fn an_email_address_is_not_a_file_reference() {
        let dir = temp_dir("email");
        // The tail of the address IS a file name here — the old fuzzy matcher
        // would have inlined it.
        std::fs::write(dir.join("example.com"), "MAIL_TRAP").unwrap();
        std::fs::write(dir.join("com"), "MAIL_TRAP_2").unwrap();

        let msg = "write to user@example.com please";
        let (out, n) = expand_refs(msg, &dir.to_string_lossy(), 1000);
        assert_eq!(n, 0, "an email address is not a file reference: {out}");
        assert_eq!(out, msg, "the message must be untouched: {out}");
        assert!(!out.contains("MAIL_TRAP"), "nothing may be inlined: {out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_python_decorator_is_not_a_file_reference() {
        let dir = temp_dir("decorator");
        std::fs::write(dir.join("property.py"), "DECORATOR_TRAP").unwrap();

        let msg = "```python\nclass A:\n    @property\n    def name(self):\n        return 1\n```";
        let (out, n) = expand_refs(msg, &dir.to_string_lossy(), 1000);
        assert_eq!(n, 0, "a decorator is not a file reference: {out}");
        assert!(!out.contains("DECORATOR_TRAP"), "nothing may be inlined: {out}");
        assert!(out.contains("@property"), "the decorator must survive: {out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_reference_to_a_protected_path_is_refused() {
        let dir = temp_dir("protected");
        // Same layout as Close's own data area: the journal lives under the
        // data root and must never be inlined into a prompt.
        let protected = dir.join(protected_dir_name()).join("task-1");
        std::fs::create_dir_all(&protected).unwrap();
        std::fs::write(protected.join("secret.txt"), "PROTECTED_SECRET").unwrap();

        let (out, n) = expand_refs("read @secret.txt", &dir.to_string_lossy(), 1000);
        assert_eq!(n, 0, "a protected path must never be inlined: {out}");
        assert!(!out.contains("PROTECTED_SECRET"), "protected content must not leak: {out}");
        assert!(out.contains("was not inlined"), "the refusal must be visible: {out}");

        // The data root itself is protected as well (the `safety` alias rule).
        let inside = close_core::paths::journal_root().join("task-1").join("x.txt");
        let reason = policy_refusal(&inside);
        assert!(
            reason.is_some(),
            "a path inside Close's own data root must be refused: {inside:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn resolution_is_deterministic() {
        let dir = temp_dir("deterministic");
        // Two candidates share the basename: the winner must not depend on the
        // order in which the directory walk happens to return them.
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::create_dir_all(dir.join("b")).unwrap();
        std::fs::write(dir.join("a").join("config.txt"), "FROM_A").unwrap();
        std::fs::write(dir.join("b").join("config.txt"), "FROM_B").unwrap();

        let mut first: Option<(String, String)> = None;
        for _ in 0..50 {
            let (out, n) = expand_refs("read @config.txt", &dir.to_string_lossy(), 1000);
            assert_eq!(n, 1, "the reference must resolve on every run: {out}");
            let chosen = injected_path(&out);
            // Windows spells the separator `\` (and may add a \\?\ prefix),
            // so compare on a normalised form; the winner is the same directory.
            let normalised = chosen.replace('\\', "/");
            assert!(normalised.ends_with("/a/config.txt"), "wrong file: {chosen}");
            match &first {
                None => first = Some((chosen, out)),
                Some((prev_path, prev_out)) => {
                    assert_eq!(prev_path, &chosen, "the same file must be chosen every time");
                    assert_eq!(prev_out, &out, "the expansion must be identical every time");
                }
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_total_injected_size_is_capped() {
        let dir = temp_dir("cap");
        for name in ["one.txt", "two.txt", "three.txt", "four.txt"] {
            std::fs::write(dir.join(name), "A".repeat(30_000)).unwrap();
        }

        let (out, n) = expand_refs(
            "read @one.txt @two.txt @three.txt @four.txt",
            &dir.to_string_lossy(),
            100_000,
        );
        let injected_bytes = out.matches('A').count();
        assert!(
            injected_bytes <= MAX_TOTAL_INJECTED_BYTES,
            "injected {injected_bytes} bytes, the cap is {MAX_TOTAL_INJECTED_BYTES}"
        );
        assert!(injected_bytes > 0, "the first references must still be inlined: {out}");
        assert!(n < 4, "the cap must stop the injection: {n} of 4");
        assert!(out.contains("size cap"), "the cap must be visible: {out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_binary_target_is_reported_not_inlined() {
        let dir = temp_dir("binary");
        std::fs::write(dir.join("x.bin"), [0x00u8, 0x01, 0x02, 0x03]).unwrap();

        let (out, n) = expand_refs("read @x.bin", &dir.to_string_lossy(), 1000);
        assert_eq!(n, 0, "a binary file is not inlined: {out}");
        assert!(
            out.contains("is binary and was not inlined"),
            "the binary target must be reported: {out}"
        );
        assert!(!out.contains("@x.bin"), "the token must be replaced by the report: {out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_exact_basename_reference_still_resolves() {
        let dir = temp_dir("exact");
        std::fs::write(dir.join("notes.txt"), "NOTE_BODY").unwrap();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("notes.txt"), "OTHER_BODY").unwrap();

        let (out, n) = expand_refs("read @notes.txt", &dir.to_string_lossy(), 1000);
        assert_eq!(n, 1, "an exact basename reference must resolve: {out}");
        assert!(out.contains("NOTE_BODY"), "the content must be injected: {out}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
