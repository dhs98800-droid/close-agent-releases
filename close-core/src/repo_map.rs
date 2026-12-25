//! v1.0.117 (M3) — a compact "file → symbols → deps" map for the system prompt.
//!
//! Why this exists: the agent's own handoff notes say "do not read 400 files to
//! find one definition". A model that cannot see the shape of a repository
//! spends its first three tool calls rediscovering it on every task. This
//! module renders a 2k-token orientation map that turns "where is X defined"
//! into one lookup.
//!
//! Deliberate approximation: symbols are found by REGEX over definition-shaped
//! lines, not by a parser. That is the only way to cover every language in the
//! tree without a new dependency, and it keeps a 10k-file scan under two
//! seconds. Anything the map gets wrong costs one `find_symbol` call — the map
//! is orientation, never truth.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use ignore::WalkBuilder;
use regex::Regex;
use serde_json::{json, Value};

/// Extensions that are code. Anything else (markdown, JSON, assets) is noise
/// for a symbol map and is skipped outright.
const CODE_EXTENSIONS: &[&str] = &[
    "rs", "js", "jsx", "ts", "tsx", "mjs", "cjs", "py", "go", "java", "kt", "kts", "swift", "c",
    "h", "cc", "cpp", "hpp", "cs", "rb", "php", "vue", "svelte", "scala", "ex", "exs",
];

/// Directory names that never carry source worth mapping. Override/append with
/// `CLOSE_REPO_MAP_SKIP` (comma separated) instead of editing this list.
const DEFAULT_SKIP_DIRS: &[&str] = &[
    ".git", ".github", ".hg", ".svn", "target", "node_modules", "dist", "out", "build",
    ".next", ".nuxt", ".svelte-kit", "coverage", "__pycache__", ".venv", "venv", "vendor",
    "Pods", ".cargo", ".cache", "tmp", ".turbo", ".idea", ".vscode",
];

/// Reading more than this from one file is pointless for a symbol map, and it
/// keeps a vendored 5 MB blob from dominating the scan.
const MAX_BYTES_PER_FILE: u64 = 64 * 1024;

/// Hard stop so a mistyped root (`/`, `~`) cannot turn the prompt into a
/// ten-minute filesystem walk.
const MAX_FILES_SCANNED: usize = 10_000;
const MAX_ENTRIES_VISITED: usize = 60_000;
const MAX_DEPTH: usize = 32;

/// Files that usually sit at a module boundary get their detail first.
const ENTRY_STEMS: &[&str] = &["main", "lib", "mod", "index", "app", "server", "db", "config"];

const DEFAULT_BUDGET_TOKENS: usize = 2_000;
const DEFAULT_TTL: Duration = Duration::from_secs(120);

struct FileMap {
    path: String,
    symbols: Vec<String>,
    /// Already normalized to a short segment (package / module / relative dir).
    deps: Vec<String>,
}

impl FileMap {
    fn score(&self) -> usize {
        let stem = Path::new(&self.path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let entry_bonus = if ENTRY_STEMS.contains(&stem) { 6 } else { 0 };
        // A file with no symbols is pure structure; keep it, but last.
        self.symbols.len() + entry_bonus
    }
}

struct Rules {
    rust_sym: Regex,
    rust_impl: Regex,
    rust_macro: Regex,
    rust_use: Regex,
    rust_mod: Regex,
    js_sym: Regex,
    js_dep: Regex,
    py_sym: Regex,
    py_dep: Regex,
    go_sym: Regex,
    go_dep: Regex,
    generic_sym: Regex,
}

fn rules() -> &'static Rules {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES.get_or_init(|| Rules {
        rust_sym: Regex::new(
            r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:const\s+)?(fn|struct|enum|trait|union|type|static|const|mod)\s+([A-Za-z_][A-Za-z0-9_]*)",
        )
        .unwrap(),
        rust_impl: Regex::new(
            r"(?m)^\s*impl(?:<[^>]*>)?\s+(?:[A-Za-z_][\w:<>,\s]*\s+for\s+)?([A-Za-z_][A-Za-z0-9_]*)",
        )
        .unwrap(),
        rust_macro: Regex::new(r"(?m)^\s*macro_rules!\s*([A-Za-z_][A-Za-z0-9_]*)").unwrap(),
        rust_use: Regex::new(r"(?m)^\s*(?:pub\s+)?use\s+(?:crate|super|self)::([A-Za-z_][A-Za-z0-9_]*)")
            .unwrap(),
        rust_mod: Regex::new(r"(?m)^\s*(?:pub\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;").unwrap(),
        js_sym: Regex::new(
            r"(?m)^[ \t]{0,2}(?:export\s+)?(?:default\s+)?(?:async\s+)?(function\*?|class|const|let|var|interface|type|enum)\s+([A-Za-z_$][\w$]*)",
        )
        .unwrap(),
        js_dep: Regex::new(r#"(?:from\s+|require\(\s*)['"]([^'"]+)['"]"#).unwrap(),
        py_sym: Regex::new(r"(?m)^\s*(?:async\s+)?(def|class)\s+([A-Za-z_]\w*)").unwrap(),
        py_dep: Regex::new(r"(?m)^\s*(?:from|import)\s+([A-Za-z_][\w.]*)").unwrap(),
        go_sym: Regex::new(r"(?m)^func\s+(?:\([^)]*\)\s*)?([A-Za-z_]\w*)|^type\s+([A-Za-z_]\w*)")
            .unwrap(),
        go_dep: Regex::new(r#"(?m)^\s*(?:\w+\s+)?"([\w./-]+)"\s*$"#).unwrap(),
        generic_sym: Regex::new(
            r"(?m)^\s*(?:export\s+|public\s+|private\s+|protected\s+|static\s+|final\s+|abstract\s+|open\s+|override\s+)*(func|fun|class|struct|interface|enum|def|module|protocol)\s+([A-Za-z_]\w*)",
        )
        .unwrap(),
    })
}

fn ext_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
}

fn skip_ext(ext: &str) -> bool {
    !CODE_EXTENSIONS.contains(&ext)
}

/// A bundled language runtime is machine payload, not source the caller will
/// edit. Detected by SHAPE (`python3.12/`, `site-packages/`), never by a path
/// from this project's layout — another repo's vendored CPython is skipped the
/// same way, and a repo that happens to have a `resources/` folder of real
/// source is still mapped.
fn is_runtime_dir(name: &str) -> bool {
    if name == "site-packages" || name == "dist-packages" {
        return true;
    }
    let Some(rest) = name.strip_prefix("python") else {
        return false;
    };
    let mut parts = rest.split('.');
    match (parts.next(), parts.next()) {
        (Some(major), Some(minor)) => {
            !major.is_empty()
                && !minor.is_empty()
                && major.chars().all(|c| c.is_ascii_digit())
                && minor.chars().all(|c| c.is_ascii_digit())
        }
        _ => false,
    }
}

/// Directory names to skip, defaults plus `CLOSE_REPO_MAP_SKIP`.
fn skip_dirs() -> HashSet<String> {
    let mut set: HashSet<String> = DEFAULT_SKIP_DIRS.iter().map(|d| d.to_string()).collect();
    if let Ok(extra) = std::env::var("CLOSE_REPO_MAP_SKIP") {
        for name in extra.split(',') {
            let name = name.trim();
            if !name.is_empty() {
                set.insert(name.to_string());
            }
        }
    }
    set
}

fn read_capped(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(4096);
    file.take(MAX_BYTES_PER_FILE).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if value.is_empty() || list.iter().any(|s| s == value) {
        return;
    }
    list.push(value.to_string());
}

/// Turn an import path into the one segment a reader can act on.
fn dep_key(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.starts_with("http:") || t.starts_with("https:") {
        return None;
    }
    let t = t.trim_start_matches('.').trim_start_matches('/');
    let seg = t.split(['/', '.', ':']).next().unwrap_or("");
    if seg.is_empty()
        || matches!(seg, "std" | "core" | "alloc" | "crate" | "super" | "self" | "index")
    {
        return None;
    }
    Some(seg.to_string())
}

fn extract(path: &Path, text: &str) -> FileMap {
    let ext = ext_of(path);
    let r = rules();
    let mut symbols: Vec<String> = Vec::new();
    let mut deps: Vec<String> = Vec::new();

    match ext.as_str() {
        "rs" => {
            for c in r.rust_sym.captures_iter(text) {
                let kind = c.get(1).map(|m| m.as_str()).unwrap_or("");
                let name = c.get(2).map(|m| m.as_str()).unwrap_or("");
                // `mod foo;` is a dependency edge, not an interesting symbol.
                if kind == "mod" {
                    push_unique(&mut deps, name);
                } else {
                    push_unique(&mut symbols, name);
                }
            }
            for c in r.rust_impl.captures_iter(text) {
                push_unique(&mut symbols, c.get(1).map(|m| m.as_str()).unwrap_or(""));
            }
            for c in r.rust_macro.captures_iter(text) {
                push_unique(&mut symbols, c.get(1).map(|m| m.as_str()).unwrap_or(""));
            }
            for c in r.rust_use.captures_iter(text) {
                if let Some(d) = c.get(1).and_then(|m| dep_key(m.as_str())) {
                    push_unique(&mut deps, &d);
                }
            }
            for c in r.rust_mod.captures_iter(text) {
                if let Some(d) = c.get(1).and_then(|m| dep_key(m.as_str())) {
                    push_unique(&mut deps, &d);
                }
            }
        }
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "vue" | "svelte" => {
            for c in r.js_sym.captures_iter(text) {
                push_unique(&mut symbols, c.get(2).map(|m| m.as_str()).unwrap_or(""));
            }
            for c in r.js_dep.captures_iter(text) {
                if let Some(d) = c.get(1).and_then(|m| dep_key(m.as_str())) {
                    push_unique(&mut deps, &d);
                }
            }
        }
        "py" => {
            for c in r.py_sym.captures_iter(text) {
                push_unique(&mut symbols, c.get(2).map(|m| m.as_str()).unwrap_or(""));
            }
            for c in r.py_dep.captures_iter(text) {
                if let Some(d) = c.get(1).and_then(|m| dep_key(m.as_str())) {
                    push_unique(&mut deps, &d);
                }
            }
        }
        "go" => {
            for c in r.go_sym.captures_iter(text) {
                let name = c.get(1).or_else(|| c.get(2)).map(|m| m.as_str()).unwrap_or("");
                push_unique(&mut symbols, name);
            }
            for c in r.go_dep.captures_iter(text) {
                if let Some(d) = c.get(1).and_then(|m| dep_key(m.as_str())) {
                    push_unique(&mut deps, &d);
                }
            }
        }
        _ => {
            for c in r.generic_sym.captures_iter(text) {
                push_unique(&mut symbols, c.get(2).map(|m| m.as_str()).unwrap_or(""));
            }
        }
    }

    // A single file never needs more than this; the renderer takes a prefix
    // anyway, and the cap bounds memory on generated files.
    symbols.truncate(40);
    deps.truncate(12);
    FileMap {
        path: path.to_string_lossy().replace('\\', "/"),
        symbols,
        deps,
    }
}

/// v3.0.6: the file ceiling, in the order that lets a user override it:
/// `CLOSE_REPO_MAP_MAX_FILES`, then [tools] repo_map_max_files, then the
/// documented 10 000. The env knob is first because the map is built on the
/// prompt path, where no config handle is in hand.
fn max_files_cap() -> usize {
    std::env::var("CLOSE_REPO_MAP_MAX_FILES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .or_else(|| {
            let n = crate::config::Config::tool_limits().repo_map_max_files;
            if n > 0 {
                Some(n)
            } else {
                None
            }
        })
        .unwrap_or(MAX_FILES_SCANNED)
}

/// One sentence naming WHERE the file ceiling came from, so the change it
/// suggests is the one that will actually work.
///
/// v3.0.6 (P2): the notice used to advise editing `[tools] repo_map_max_files`
/// unconditionally, but CLOSE_REPO_MAP_MAX_FILES takes precedence over it --
/// the reader would edit the config, see no change, and conclude the map was
/// broken.
fn cap_source_hint() -> String {
    if let Some(raw) = std::env::var("CLOSE_REPO_MAP_MAX_FILES")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| v.parse::<usize>().ok().filter(|n| *n > 0).is_some())
    {
        return format!(
            "the ceiling comes from CLOSE_REPO_MAP_MAX_FILES={raw}, which overrides the config; change that variable"
        );
    }
    if crate::config::Config::tool_limits().repo_map_max_files > 0 {
        "raise [tools] repo_map_max_files".to_string()
    } else {
        "the built-in ceiling applies; set [tools] repo_map_max_files (or CLOSE_REPO_MAP_MAX_FILES) to raise it"
            .to_string()
    }
}

/// v3.0.6: what the ceiling hid. A map that stopped early must SAY so; a
/// silent cut is how a reader concludes the tree has no more files.
#[derive(Debug, Clone, Copy, Default)]
pub struct WalkStats {
    /// Code files the walk found but did not map.
    pub not_mapped: usize,
    /// False when the walk itself stopped early, so not_mapped is a floor.
    pub exact: bool,
}

/// Unit tests inside this module walk the tree directly; the product path goes
/// through `walk_with_cap` with the configured ceiling.
#[cfg(test)]
fn walk(root: &Path) -> (Vec<FileMap>, usize) {
    let (records, symbols, _) = walk_with_cap(root, max_files_cap());
    (records, symbols)
}

/// Walk `root` and map at most `max_files` code files.
///
/// v3.0.6: the walk is the ripgrep `ignore` walker, so .gitignore (nested, a
/// parent directory scope and .ignore files) removes generated trees before
/// they are read. The name table below is kept ON PURPOSE: a map is an
/// orientation summary, so a dependency or build directory is dropped even
/// when a repository forgot to ignore it. grep_files takes the opposite
/// stance because a search must find what the user asks for.
fn walk_with_cap(root: &Path, max_files: usize) -> (Vec<FileMap>, usize, WalkStats) {
    let cap = max_files.max(1);
    let skip = skip_dirs();
    let mut files: Vec<PathBuf> = Vec::new();
    let mut visited = 0usize;
    let mut not_mapped = 0usize;
    let mut exact = true;

    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .parents(true)
        .ignore(true)
        .git_global(true)
        .git_ignore(true)
        .git_exclude(true)
        // A folder with a .gitignore is respected even when it is not a repo.
        .require_git(false)
        .follow_links(false)
        .max_depth(Some(MAX_DEPTH))
        // Sorted so the output is byte-stable across runs and machines.
        .sort_by_file_path(|a, b| a.cmp(b));
    builder.filter_entry(move |entry| {
        if entry.depth() == 0 {
            return true;
        }
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            return true;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        !(skip.contains(&name) || name.starts_with(".git") || is_runtime_dir(&name))
    });

    for entry in builder.build() {
        visited += 1;
        if visited > MAX_ENTRIES_VISITED {
            exact = false;
            break;
        }
        let Ok(entry) = entry else { continue };
        let Some(file_type) = entry.file_type() else { continue };
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        if skip_ext(&ext_of(path)) {
            continue;
        }
        if files.len() < cap {
            files.push(path.to_path_buf());
        } else {
            not_mapped += 1;
        }
    }
    files.sort();
    let mut out = Vec::with_capacity(files.len());
    let mut symbols = 0usize;
    for f in &files {
        let Some(text) = read_capped(f) else { continue };
        // Store the path RELATIVE to the scanned root: `close-gui/src/db.rs`
        // reads better than `./close-gui/src/db.rs` and saves bytes that the
        // symbol budget can use.
        let rel = f.strip_prefix(root).unwrap_or(f);
        let map = extract(rel, &text);
        symbols += map.symbols.len();
        out.push(map);
    }
    (out, symbols, WalkStats { not_mapped, exact })
}

/// Order each file's symbols by how DISTINCTIVE they are (document frequency
/// across the tree, rarest first).
///
/// Why: taking the first N symbols of a file shows its structs and its most
/// generic helpers (`open`, `conn`), which is exactly what a reader does not
/// need. `set_session_pinned` is worth more than `open` because it is the name
/// that answers "where is the pin handled?" — and it is rare, so rarity is a
/// query-independent proxy for usefulness.
fn rank_symbols_by_rarity(records: &mut [FileMap]) {
    let mut df: HashMap<String, usize> = HashMap::new();
    for r in records.iter() {
        let mut seen: HashSet<&str> = HashSet::new();
        for s in &r.symbols {
            if seen.insert(s.as_str()) {
                *df.entry(s.clone()).or_insert(0) += 1;
            }
        }
    }
    for r in records.iter_mut() {
        let old = std::mem::take(&mut r.symbols);
        let mut order: Vec<usize> = (0..old.len()).collect();
        // Ties keep source order, so two runs still agree byte for byte.
        order.sort_by_key(|&i| (df.get(&old[i]).copied().unwrap_or(1), i));
        r.symbols = order.into_iter().map(|i| old[i].clone()).collect();
    }
}

/// Rank by information density, break ties by path so two runs agree.
fn ranked(records: &[FileMap]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..records.len()).collect();
    idx.sort_by(|&a, &b| {
        records[b]
            .score()
            .cmp(&records[a].score())
            .then_with(|| records[a].path.cmp(&records[b].path))
    });
    idx
}

fn pick_symbols(list: &[String], k: usize) -> Vec<String> {
    if k == 0 || list.is_empty() {
        return Vec::new();
    }
    if k >= list.len() {
        return list.to_vec();
    }
    if k == 1 {
        return list.first().cloned().into_iter().collect();
    }
    // Evenly spaced: a symbol is as likely to be declared at the end of a file
    // as at the top, and "first N" systematically missed the tail.
    let n = list.len();
    let mut idx: Vec<usize> = (0..k).map(|i| i * (n - 1) / (k - 1)).collect();
    idx.sort_unstable();
    idx.dedup();
    idx.into_iter().map(|i| list[i].clone()).collect()
}

/// Render at a given detail level.
///
/// `boost_n` files (the highest-ranked ones) get `boost_k` evenly-spaced
/// symbols; every other file gets `symbol_cap`. Detail is concentrated where
/// it is worth most instead of spending the same one symbol on all 200 files.
fn render_with(
    records: &[FileMap],
    rank: &[usize],
    symbol_cap: usize,
    dep_cap: usize,
    max_files: usize,
    boost_n: usize,
    boost_k: usize,
) -> String {
    let keep: HashSet<usize> = rank.iter().take(max_files).copied().collect();
    let boosted: HashSet<usize> = rank.iter().take(boost_n).copied().collect();
    let mut lines: Vec<(usize, &FileMap)> = records
        .iter()
        .enumerate()
        .filter(|(i, _)| keep.contains(i))
        .map(|(i, r)| (i, r))
        .collect();
    lines.sort_by(|a, b| a.1.path.cmp(&b.1.path));
    let mut out = String::with_capacity(lines.len() * 64);
    for (i, r) in &lines {
        out.push_str(&r.path);
        let cap = if boosted.contains(i) && boost_k > symbol_cap {
            boost_k
        } else {
            symbol_cap
        };
        let picked = pick_symbols(&r.symbols, cap);
        if !picked.is_empty() {
            out.push_str(": ");
            out.push_str(&picked.join(", "));
            if r.symbols.len() > picked.len() {
                out.push_str(&format!(" +{}", r.symbols.len() - picked.len()));
            }
        }
        if dep_cap > 0 && !r.deps.is_empty() {
            out.push_str(" <- ");
            out.push_str(&r.deps.iter().take(dep_cap).cloned().collect::<Vec<_>>().join(", "));
        }
        out.push('\n');
    }
    if records.len() > lines.len() {
        out.push_str(&format!(
            "... {} more file(s) not shown (use glob_files / find_symbol)\n",
            records.len() - lines.len()
        ));
    }
    out
}

fn budget_tokens_from_env() -> usize {
    std::env::var("CLOSE_REPO_MAP_TOKENS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_BUDGET_TOKENS)
}

fn ttl_from_env() -> Duration {
    std::env::var("CLOSE_REPO_MAP_TTL_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_TTL)
}

/// One render, with its measurements. Everything the CLI prints comes from here
/// so the reported numbers can never drift from the text that ships.
pub struct MapReport {
    pub text: String,
    pub files: usize,
    pub symbols: usize,
    pub shown: usize,
    /// v3.0.6: code files the file ceiling kept out of the map.
    pub not_mapped: usize,
    pub tokens: usize,
    pub chars: usize,
    pub elapsed_ms: u128,
    pub budget_tokens: usize,
}

pub fn render_report(root: &Path, budget_tokens: usize) -> MapReport {
    render_report_with_cap(root, budget_tokens, max_files_cap())
}

/// [`render_report`] with the file ceiling given explicitly.
///
/// The ceiling is a parameter, not only a setting, so a test can prove the
/// "not mapped" note without creating ten thousand files.
pub fn render_report_with_cap(root: &Path, budget_tokens: usize, max_files: usize) -> MapReport {
    let started = Instant::now();
    let (mut records, symbols, stats) = walk_with_cap(root, max_files);
    rank_symbols_by_rarity(&mut records);
    let rank = ranked(&records);
    let budget = budget_tokens.max(1);

    // The header is part of the shipped string, so it counts against the budget
    // — 1.0.117's first cut measured only the body and overshot by 22 tokens.
    let header = format!(
        "REPO MAP: {} file(s), {} symbol(s). `path: symbols <- deps`; symbols are a sample. \\
         Check here FIRST for a symbol's file before calling grep.\n",
        records.len(),
        symbols
    );

    // Try progressively less detail; the first shape that fits wins. Detail
    // goes to the highest-ranked files first (a 40-symbol data layer is worth
    // more than a 2-symbol helper), and file coverage shrinks only as needed.
    let passes: [(usize, usize, usize, usize); 5] = [
        // (symbol_cap, dep_cap, boost_n, boost_k)
        (1, 1, 12, 6),
        (1, 1, 20, 4),
        (1, 0, 30, 3),
        (1, 0, 0, 1),
        (1, 0, 0, 1),
    ];
    let mut text = String::new();
    let mut shown = 0usize;
    // The best (largest) file count seen so far, used when even the plainest
    // detail level cannot keep half the tree.
    let mut best: Option<(String, usize)> = None;
    for (symbol_cap, dep_cap, boost_n, boost_k) in passes {
        let whole = render_with(&records, &rank, symbol_cap, dep_cap, records.len(), boost_n, boost_k);
        if crate::tokenizer::estimate(&format!("{header}{whole}")) <= budget {
            text = format!("{header}{whole}");
            shown = records.len();
            break;
        }
        let (mut lo, mut hi) = (0usize, records.len());
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            let candidate = render_with(&records, &rank, symbol_cap, dep_cap, mid, boost_n, boost_k);
            if crate::tokenizer::estimate(&format!("{header}{candidate}")) <= budget {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        if lo == 0 {
            continue;
        }
        let candidate = format!(
            "{header}{}",
            render_with(&records, &rank, symbol_cap, dep_cap, lo, boost_n, boost_k)
        );
        if best.as_ref().map(|(_, n)| lo > *n).unwrap_or(true) {
            best = Some((candidate.clone(), lo));
        }
        // Stop once a detail level keeps at least half the tree.
        if lo * 2 >= records.len() {
            text = candidate;
            shown = lo;
            break;
        }
    }
    if text.is_empty() {
        match best {
            Some((candidate, n)) => {
                text = candidate;
                shown = n;
            }
            None => text = header.clone(),
        }
    }

    // v3.0.6: the ceiling, said out loud. Appended AFTER the budget
    // measurement on purpose: a warning that the map is incomplete is worth a
    // few tokens, and a silent cut is how a reader concludes the tree has no
    // more files.
    //
    // P2 fixes two holes here:
    //  * the notice only appeared when a file had been COUNTED as unmapped, so a
    //    walk stopped by the entry ceiling could report nothing at all
    //    (`!stats.exact` with not_mapped == 0) -- the exact case where saying
    //    nothing is most misleading;
    //  * the advice always said "raise [tools] repo_map_max_files", which does
    //    nothing when CLOSE_REPO_MAP_MAX_FILES is set (the env knob wins).
    // P2-46: when even the plainest detail level fits nothing, the text fell
    // back to the bare header (file/symbol totals) with no entry and no word
    // that entries were omitted — the system prompt showed "REPO MAP: N
    // file(s), M symbol(s)" and nothing else, which reads like an empty map.
    if shown == 0 && !records.is_empty() {
        text.push_str(&format!(
            "... no file is shown: the budget ({budget} tokens) is too small for even one entry; {} file(s) are omitted (raise [tools] repo_map_tokens or CLOSE_REPO_MAP_TOKENS)\n",
            records.len()
        ));
    }
    if stats.not_mapped > 0 || !stats.exact {
        let lead = if stats.exact { "" } else { "at least " };
        let what = if stats.not_mapped > 0 {
            format!("{lead}{} more code file(s) not mapped", stats.not_mapped)
        } else {
            "the walk hit its entry ceiling before it could count what it left out"
                .to_string()
        };
        text.push_str(&format!(
            "... {what} ({} file(s) mapped; {})\n",
            records.len(),
            cap_source_hint()
        ));
    }

    MapReport {
        tokens: crate::tokenizer::estimate(&text),
        chars: text.chars().count(),
        text,
        files: records.len(),
        symbols,
        shown,
        not_mapped: stats.not_mapped,
        elapsed_ms: started.elapsed().as_millis(),
        budget_tokens: budget,
    }
}

struct CacheEntry {
    report: MapReport,
    built_at: Instant,
}

fn cache() -> &'static Mutex<HashMap<PathBuf, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Uncached render (tests and `close map` use this so every measurement is real).
pub fn render(root: &Path, budget_tokens: usize) -> String {
    render_report(root, budget_tokens).text
}

/// The system-prompt section. Empty when the directory has no code, when the
/// map is disabled (`CLOSE_REPO_MAP_TOKENS=0`), or when the scan found nothing.
pub fn prompt_section(root: &Path) -> String {
    let budget = budget_tokens_from_env();
    if budget == 0 || !root.is_dir() {
        return String::new();
    }
    let key = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let report = {
        let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        let fresh = guard
            .get(&key)
            .filter(|e| e.built_at.elapsed() < ttl_from_env())
            .map(|e| e.report.text.clone());
        match fresh {
            Some(text) => text,
            None => {
                let r = render_report(&key, budget);
                let text = r.text.clone();
                guard.insert(key, CacheEntry { report: r, built_at: Instant::now() });
                text
            }
        }
    };
    if !report.contains("REPO MAP:") || report.starts_with("REPO MAP: 0 file") {
        return String::new();
    }
    format!(
        "\n\n==================== REPO MAP (orientation only — verify before editing) ====================\n{report}"
    )
}

/// Drop the cache (tests, and the CLI after a scan).
pub fn invalidate_cache() {
    cache().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Machine-readable stats for `close map --json`.
pub fn report_json(r: &MapReport) -> Value {
    json!({
        "files": r.files,
        "symbols": r.symbols,
        "shown": r.shown,
        "not_mapped": r.not_mapped,
        "chars": r.chars,
        "tokens": r.tokens,
        "budget_tokens": r.budget_tokens,
        "elapsed_ms": r.elapsed_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(dir: &Path, name: &str, body: &str) {
        let p = dir.join(name);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut f = std::fs::File::create(p).unwrap();
        f.write_all(body.as_bytes()).unwrap();
    }

    /// v3.0.6 (P2): the notice used to tell the reader to edit the config even
    /// when the env var was what set the ceiling (the env var wins, so the edit
    /// changed nothing).
    #[test]
    fn the_ceiling_notice_names_the_source_that_actually_sets_it() {
        let _g = crate::test_support::lock_env();
        let prev = std::env::var("CLOSE_REPO_MAP_MAX_FILES").ok();
        std::env::set_var("CLOSE_REPO_MAP_MAX_FILES", "1234");
        let hint = cap_source_hint();
        match prev {
            Some(v) => std::env::set_var("CLOSE_REPO_MAP_MAX_FILES", v),
            None => std::env::remove_var("CLOSE_REPO_MAP_MAX_FILES"),
        }
        assert!(
            hint.contains("CLOSE_REPO_MAP_MAX_FILES"),
            "the notice must name the variable that set the cap: {hint}"
        );
        assert!(
            !hint.contains("[tools] repo_map_max_files") || hint.contains("overrides"),
            "and must not send the reader to a key that is being overridden: {hint}"
        );
    }

    #[test]
    fn extracts_rust_symbols_and_deps() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "src/a.rs",
            "use crate::providers::x;\nmod inner;\npub struct Foo;\nimpl Foo {\n    fn bar(&self) {}\n}\npub fn baz() {}\n",
        );
        let (records, symbols) = walk(dir.path());
        assert_eq!(records.len(), 1);
        assert_eq!(symbols, 3, "Foo, bar, baz");
        let r = &records[0];
        assert!(r.symbols.contains(&"Foo".to_string()));
        assert!(r.symbols.contains(&"baz".to_string()));
        assert!(r.deps.contains(&"providers".to_string()));
        assert!(r.deps.contains(&"inner".to_string()));
    }

    #[test]
    fn extracts_js_and_python_symbols() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "web/app.js", "import x from './util/helpers';\nexport function boot() {}\nclass Panel {}\nconst api = 1;\n");
        write(dir.path(), "py/tool.py", "import os\nfrom pkg.mod import thing\n\ndef run():\n    pass\nclass Job:\n    pass\n");
        let (records, _) = walk(dir.path());
        let js = records.iter().find(|r| r.path.ends_with("app.js")).unwrap();
        assert!(js.symbols.contains(&"boot".to_string()));
        assert!(js.symbols.contains(&"Panel".to_string()));
        assert!(js.deps.contains(&"util".to_string()), "deps: {:?}", js.deps);
        let py = records.iter().find(|r| r.path.ends_with("tool.py")).unwrap();
        assert!(py.symbols.contains(&"run".to_string()));
        assert!(py.symbols.contains(&"Job".to_string()));
        assert!(py.deps.contains(&"pkg".to_string()), "deps: {:?}", py.deps);
    }

    #[test]
    fn skips_vendored_and_non_code_files() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "src/keep.rs", "pub fn keep() {}\n");
        write(dir.path(), "node_modules/x/index.js", "function nope() {}\n");
        write(dir.path(), "target/debug/junk.rs", "fn nope() {}\n");
        write(dir.path(), "README.md", "# docs\n");
        let (records, _) = walk(dir.path());
        let paths: Vec<&str> = records.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths.len(), 1, "only src/keep.rs: {paths:?}");
        assert!(paths[0].ends_with("keep.rs"));
    }

    /// A bundled CPython stdlib is thousands of files that nobody edits. It is
    /// recognised by SHAPE so the rule travels to any repository.
    #[test]
    fn skips_a_bundled_language_runtime_by_shape() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "app/main.py", "def main(): pass\n");
        write(dir.path(), "resources/python/lib/python3.12/os.py", "def getcwd(): pass\n");
        write(dir.path(), "venv/lib/site-packages/pkg/mod.py", "class Mod: pass\n");
        let (records, _) = walk(dir.path());
        let paths: Vec<&str> = records.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths.len(), 1, "stdlib must be skipped: {paths:?}");
        assert!(paths[0].ends_with("main.py"));
    }

    #[test]
    fn budget_is_a_hard_cap_and_truncation_is_announced() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..80 {
            write(
                dir.path(),
                &format!("src/mod{}.rs", i),
                &format!("pub fn function_number_{i}() {{}}\npub struct StructNumber{i};\n"),
            );
        }
        let report = render_report(dir.path(), 300);
        assert!(
            report.tokens <= 300,
            "map must respect the budget: {} tokens",
            report.tokens
        );
        assert!(report.text.contains("REPO MAP: 80 file(s)"));
        assert!(
            report.text.contains("more file(s) not shown"),
            "truncation must be explicit:\n{}",
            report.text
        );
    }

    /// The point of even sampling: a symbol at the END of a file must still
    /// reach the map. "First N" showed only the declarations at the top, which
    /// is what made the real query ("where is the pin handled?") fail while the
    /// file itself was already listed.
    #[test]
    fn a_tail_symbol_survives_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        let mut body = String::new();
        for i in 0..30 {
            body.push_str(&format!("pub fn helper_{i:02}() {{}}\n"));
        }
        // Declared last — the shape of a method added long after the struct.
        body.push_str("pub fn set_session_pinned() {}\n");
        write(dir.path(), "src/db.rs", &body);
        let report = render_report(dir.path(), 2_000);
        assert!(
            report.text.contains("set_session_pinned"),
            "the map dropped the tail symbol:\n{}",
            report.text
        );
    }

    #[test]
    fn output_is_stable_across_runs() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..5 {
            write(dir.path(), &format!("a/{i}.rs", i = i), "pub fn f() {}\n");
        }
        let a = render(dir.path(), 2_000);
        let b = render(dir.path(), 2_000);
        assert_eq!(a, b);
    }

    #[test]
    fn empty_directory_yields_no_section() {
        let dir = tempfile::tempdir().unwrap();
        let section = prompt_section(dir.path());
        assert!(section.is_empty(), "no code → no section, got {section:?}");
    }

    #[test]
    fn prompt_section_carries_the_map_and_its_budget() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "src/db.rs", "pub struct SessionRow;\npub fn set_session_pinned() {}\n");
        let section = prompt_section(dir.path());
        assert!(section.contains("REPO MAP"));
        assert!(section.contains("set_session_pinned"), "the whole point: {section}");
        assert!(crate::tokenizer::estimate(&section) < 2_200, "section must stay near 2k tokens");
    }
}

#[cfg(test)]
mod p2b_p2_tests {
    use super::*;

    /// P2-46: with a budget too small for even one entry the map degraded to
    /// the bare header (totals only) with no word that every file was omitted.
    #[test]
    fn p2_46_tiny_budget_says_no_file_is_shown() {
        let dir = tempfile::tempdir().expect("tmpdir");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        for i in 0..3 {
            std::fs::write(
                dir.path().join("src").join(format!("m{i}.rs")),
                format!("pub fn f{i}() {{}}\n"),
            )
            .unwrap();
        }
        let report = render_report(dir.path(), 1);
        assert!(
            report.text.contains("no file is shown"),
            "the header-only fallback must say that nothing is shown:\n{}",
            report.text
        );
        assert!(
            report.text.contains("3 file(s) are omitted"),
            "the omitted count must be stated:\n{}",
            report.text
        );
    }
}
