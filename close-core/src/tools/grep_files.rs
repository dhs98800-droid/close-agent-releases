//! grep_files - content search with ripgrep semantics.
//!
//! v3.0.6: the scanner behind grep_files is the ripgrep stack, not a hand
//! rolled recursion.
//!
//! * The `ignore` crate walks the tree, so .gitignore (nested ones, one in a
//!   parent of the search root, git's global excludes and .ignore files)
//!   decides what is searched. There is deliberately NO name-based skip list:
//!   a directory the repository does not ignore is searched, including a
//!   top-level dist/ or build/ that holds the user's own files. Build output
//!   is skipped because the repository says so, not because of its name.
//! * The `regex` crate matches, so a query may be a real pattern.
//!
//! A query that does not COMPILE as a regex is searched as plain text, which
//! keeps the old literal behaviour intact: foo.bar( is not a valid regex, so
//! those exact characters are searched and neither '.' nor '(' becomes a
//! wildcard. A valid regex that matches nothing is retried once as plain
//! text (arr[0] is a character class to a regex engine, but a user typing it
//! means the literal text), so a literal query can never silently lose its
//! hits.
//!
//! What is user-visible is unchanged (I8): the tool name, the parameter names
//! (query / dir / context / max_results) and the output shape
//! ("N match(es) for 'q':" then "path:line: text"). The ceilings are settings
//! now ([tools] grep_max_results / grep_max_matches / grep_timeout_secs);
//! when the scan stops before the end of the tree, the result says how many
//! hits it did not show.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ignore::WalkBuilder;

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

/// The tool's own default for max_results, when neither the call nor
/// [tools] grep_max_results says otherwise.
pub const DEFAULT_MAX_RESULTS: usize = 50;
/// How many matches the scan COUNTS before it reports "at least N more".
pub const DEFAULT_MAX_MATCHES: usize = 2_000;
/// The scan ceiling in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 10;
/// A file larger than this is not read: decoding a multi-GB blob would OOM.
const MAX_BYTES_PER_FILE: u64 = 8 * 1024 * 1024;
/// How deep the walk may go. A mistyped root ('/', '~') must still finish.
const MAX_DEPTH: usize = 32;
/// How much of a file is inspected for a NUL byte before it counts as binary.
const BINARY_PROBE_BYTES: usize = 8 * 1024;

/// One matching line.
pub struct Hit {
    pub path: PathBuf,
    /// 1-based line number.
    pub line: usize,
    pub text: String,
}

/// Largest context window honoured by `grep_files` (lines on each side).
pub const MAX_CONTEXT_LINES: u64 = 100;

/// What one pass over the tree produced.
pub struct ScanOutcome {
    /// At most `keep` records, in walk order.
    pub hits: Vec<Hit>,
    /// How many matching lines were seen, counted up to `max_matches`.
    pub counted: usize,
    pub timed_out: bool,
    /// True when counting stopped at the ceiling, so `counted` is a floor.
    pub count_capped: bool,
    /// Files skipped because they are larger than the per-file byte ceiling.
    ///
    /// v3.0.6 tool audit (T-P2-36): `continue` on its own, so a repository whose
    /// only match was in a 9 MB log answered "no matches" with no hint that the
    /// file had not been read.
    pub skipped_large: usize,
    /// Files skipped because they look binary (a NUL byte, or UTF-16 text).
    pub skipped_binary: usize,
    /// True when the walk hit the depth ceiling, so deeper subtrees were not
    /// searched at all.
    pub depth_cut: bool,
    /// How many credential-bearing files the walk REFUSED to open.
    ///
    /// v3.0.6 tool audit (T-P0-3): the scanner used to read every file the walk
    /// reached, including `.env`, `id_rsa` and `*.pem`, and hand matching lines
    /// back verbatim. That made `grep_files` a complete bypass of `read_file`'s
    /// credential refusal: one call with a query of `.` returned the private key.
    /// The refusal is `path_policy`'s (same list, same symlink resolution); this
    /// counter only lets the reply SAY that files were skipped, so a missing hit
    /// is never mistaken for "the secret is not in the tree".
    pub skipped_credentials: usize,
}

/// The two ceilings and the clock for one scan.
#[derive(Debug, Clone, Copy)]
pub struct ScanLimits {
    /// How many full records to keep (the rest are only counted).
    pub keep: usize,
    /// How far to count before giving up on an exact total.
    pub max_matches: usize,
    pub timeout: Duration,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            keep: DEFAULT_MAX_MATCHES,
            max_matches: DEFAULT_MAX_MATCHES,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        }
    }
}

/// How a query is matched.
pub enum Matcher {
    Regex(regex::Regex),
    Literal(String),
}

impl Matcher {
    pub fn is_literal(&self) -> bool {
        matches!(self, Matcher::Literal(_))
    }

    fn is_match(&self, line: &str) -> bool {
        match self {
            Matcher::Regex(re) => re.is_match(line),
            Matcher::Literal(text) => line.contains(text.as_str()),
        }
    }
}

/// A query is a REGEX when it compiles as one (ripgrep semantics), and plain
/// text when it does not.
///
/// The compile test is what keeps the old contract: a literal query that is
/// not valid regex syntax (foo.bar(, a lone [, a trailing backslash) is
/// searched character for character instead of failing.
pub fn matcher_for(query: &str) -> Matcher {
    match regex::Regex::new(query) {
        Ok(re) => Matcher::Regex(re),
        Err(_) => Matcher::Literal(query.to_string()),
    }
}

/// Does the query contain a character a regex engine reads as an operator?
/// A query without one cannot mean anything but itself.
pub fn has_meta(query: &str) -> bool {
    query.chars().any(|c| "\\^$.|?*+()[]{}".contains(c))
}

/// VCS metadata is the only thing this scanner refuses by NAME: it is never
/// source, it is never a search target, and a packed object is not text.
///
/// Exactly .git / .hg / .svn: a directory named .github or .gitlab holds CI
/// configuration the user may well be searching for, so a prefix test would
/// hide source.
fn is_vcs_dir(name: &str) -> bool {
    matches!(name, ".git" | ".hg" | ".svn")
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_PROBE_BYTES).any(|b| *b == 0)
}

/// Walk `root` and collect the lines `matcher` hits.
///
/// Order is the walk order with each directory's entries sorted by path, so
/// two runs over the same tree return the same result byte for byte.
pub fn scan(root: &Path, matcher: &Matcher, limits: ScanLimits) -> ScanOutcome {
    scan_with(root, matcher, limits, None)
}

/// [`scan`], restricted to the files `include` (a glob, e.g. `*.rs`) matches.
///
/// v3.0.6 tool audit (T-P1-9): `smart_grep` took an `include` glob and its
/// re-route to `grep_files` dropped it, so a search meant for one language
/// silently covered the whole tree. The filter is the `ignore` crate's
/// override list — the same walker, the same ordering — so a whitelist pattern
/// only ever REMOVES files from the scan.
pub fn scan_with(
    root: &Path,
    matcher: &Matcher,
    limits: ScanLimits,
    include: Option<&str>,
) -> ScanOutcome {
    // P2-38 same family: limits.timeout is a Duration supplied by callers
    // (ScanLimits is public). Duration::MAX would overflow Instant + Duration
    // and panic; a deadline that cannot be represented means "no deadline".
    let deadline = Instant::now().checked_add(limits.timeout);
    let keep = limits.keep.max(1);
    let cap = limits.max_matches.max(keep);
    let mut hits: Vec<Hit> = Vec::new();
    let mut counted = 0usize;
    let mut timed_out = false;
    let mut count_capped = false;
    let mut skipped_credentials = 0usize;
    let mut skipped_large = 0usize;
    let mut skipped_binary = 0usize;
    let mut depth_cut = false;

    let mut builder = WalkBuilder::new(root);
    builder
        // A dotfile can be source (.eslintrc.js, .env.example): only VCS
        // metadata is skipped, and it is skipped below by name.
        .hidden(false)
        // A .gitignore ABOVE the search root still applies; this is what makes
        // a search inside one package of a monorepo behave like the repo.
        .parents(true)
        .ignore(true)
        .git_global(true)
        .git_ignore(true)
        .git_exclude(true)
        // A directory that carries a .gitignore is respected even when it is
        // not a git repository: 'this is generated' is the user's statement
        // either way.
        .require_git(false)
        .follow_links(false)
        .max_depth(Some(MAX_DEPTH))
        .sort_by_file_path(|a, b| a.cmp(b));
    if let Some(pattern) = include {
        // Validated by the caller; an override list that fails to build would
        // mean the filter silently did nothing, so treat it as "no file matches".
        match ignore::overrides::OverrideBuilder::new(root).add(pattern).and_then(|b| b.build()) {
            Ok(overrides) => {
                builder.overrides(overrides);
            }
            Err(_) => {
                return ScanOutcome {
                    hits: Vec::new(),
                    counted: 0,
                    timed_out: false,
                    count_capped: false,
                    skipped_credentials: 0,
                    skipped_large: 0,
                    skipped_binary: 0,
                    depth_cut: false,
                };
            }
        }
    }
    builder.filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            return true;
        }
        !is_vcs_dir(&entry.file_name().to_string_lossy())
    });

    'walk: for entry in builder.build() {
        if deadline.is_some_and(|d| Instant::now() > d) {
            timed_out = true;
            break;
        }
        let Ok(entry) = entry else { continue };
        let Some(file_type) = entry.file_type() else { continue };
        // The walker stops AT max_depth; an entry sitting on the boundary means
        // there was more below it.
        if entry.depth() >= MAX_DEPTH && file_type.is_dir() {
            depth_cut = true;
        }
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        // v3.0.6 tool audit (T-P0-3): a credential file is never opened, and it
        // is refused by the SHARED policy — the same names, the same
        // `.env.*` prefix rule and the same symlink resolution `read_file`
        // uses — so the two tools can never disagree about what a secret is.
        if matches!(
            crate::path_policy::refusal(path),
            Some(crate::path_policy::PathRefusal::Credentials)
        ) {
            skipped_credentials += 1;
            continue;
        }
        if path
            .metadata()
            .map(|m| m.len() > MAX_BYTES_PER_FILE)
            .unwrap_or(false)
        {
            skipped_large += 1;
            continue;
        }
        let Ok(bytes) = std::fs::read(path) else {
            // An unreadable file is not "no match" either.
            skipped_binary += 1;
            continue;
        };
        if is_binary(&bytes) {
            skipped_binary += 1;
            continue;
        }
        let content = crate::util::decode_text(&bytes);
        for (i, line) in content.lines().enumerate() {
            // One very long file must not be able to run past the clock.
            if (i & 0x3ff) == 0 && deadline.is_some_and(|d| Instant::now() > d) {
                timed_out = true;
                break 'walk;
            }
            if !matcher.is_match(line) {
                continue;
            }
            counted += 1;
            if hits.len() < keep {
                hits.push(Hit {
                    path: path.to_path_buf(),
                    line: i + 1,
                    text: line.to_string(),
                });
            }
            if counted >= cap {
                count_capped = true;
                break 'walk;
            }
        }
    }

    ScanOutcome {
        hits,
        counted,
        timed_out,
        count_capped,
        skipped_credentials,
        skipped_large,
        skipped_binary,
        depth_cut,
    }
}

/// The old prefix, with the configured number in it. Keeping the exact words
/// matters: a card and a log line both show it.
pub fn timeout_note(secs: u64) -> String {
    format!("scan timed out after {secs}s - results are partial")
}

/// The search ceilings as configured, with the documented defaults for 0.
#[derive(Debug, Clone, Copy)]
pub struct ScanSettings {
    pub max_results: usize,
    pub max_matches: usize,
    pub timeout_secs: u64,
}

impl ScanSettings {
    pub fn from_config() -> Self {
        let t = crate::config::Config::tool_limits();
        Self {
            max_results: if t.grep_max_results == 0 { DEFAULT_MAX_RESULTS } else { t.grep_max_results },
            max_matches: if t.grep_max_matches == 0 { DEFAULT_MAX_MATCHES } else { t.grep_max_matches },
            timeout_secs: if t.grep_timeout_secs == 0 { DEFAULT_TIMEOUT_SECS } else { t.grep_timeout_secs },
        }
    }

    pub fn limits(&self, show: usize) -> ScanLimits {
        let cap = self.max_matches.max(1);
        ScanLimits {
            keep: show.min(cap).max(1),
            max_matches: cap,
            timeout: Duration::from_secs(self.timeout_secs.max(1)),
        }
    }
}

/// Plain-text search, for the symbol tools: a symbol name is never a pattern.
///
/// P2-41: returns `count_capped` alongside the rows. The counter ceiling
/// (grep_max_matches) stops the walk early, and dropping that flag made
/// find_symbol / find_references answer "no definition found" or a bare count
/// with no hint that the tree was not searched to the end.
fn literal_hits(
    root: &Path,
    query: &str,
    limits: ScanLimits,
) -> (Vec<(PathBuf, usize, String)>, bool, bool, u64) {
    let settings = ScanSettings::from_config();
    let outcome = scan(root, &Matcher::Literal(query.to_string()), limits);
    let rows = outcome
        .hits
        .into_iter()
        .map(|h| (h.path, h.line, h.text))
        .collect();
    (
        rows,
        outcome.timed_out,
        outcome.count_capped,
        settings.timeout_secs,
    )
}

/// The note a symbol search appends when the counting ceiling stopped the scan.
fn symbol_cap_note(settings: &ScanSettings) -> String {
    format!(
        "... scan stopped counting at {} hits; more may exist (raise [tools] grep_max_matches to count further)\n",
        settings.max_matches.max(1)
    )
}

/// W2: format LSP symbol/usage results with the SAME output shape as the text
/// search (header + path:line: snippet lines) so tool output is unchanged (I8).
fn format_symbols(kind: &str, symbol: &str, syms: &[close_lsp::Sym], max: usize) -> String {
    let mut out = String::new();
    let mut shown = 0usize;
    for s in syms {
        if shown >= max {
            break;
        }
        let src = read_source_line(&s.path, s.line);
        let text = if src.trim().is_empty() { s.text.clone() } else { src };
        out.push_str(&format!("{}:{}: {}\n", s.path, s.line, clip(&text, 200).trim_end()));
        shown += 1;
    }
    if kind == "definition" {
        format!("{shown} definition(s) for '{symbol}':\n{out}")
    } else {
        format!("{shown} usage(s) of '{symbol}':\n{out}")
    }
}

/// Read one 1-based line of a file (best effort; empty on failure).
fn read_source_line(path: &str, line: usize) -> String {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|c| c.lines().nth(line.saturating_sub(1)).map(String::from))
        .unwrap_or_default()
}

pub struct GrepFilesTool;

impl Tool for GrepFilesTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "grep_files".into(),
            description: "Search file contents. The query is a REGEX (Rust syntax): \
                'fn \\w+\\(', 'Foo|Bar', '^import'. .gitignore (including nested ones, a \
                parent directory's, and .ignore files) decides what is skipped, so build \
                output the repository ignores is not searched and a directory it does not \
                ignore is. Returns matching lines with file:line and surrounding context."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["query"],
                serde_json::json!({
                    "query": { "type": "string", "description": "Regex to search. A query that is not a valid regex is searched as plain text, so literal queries keep working" },
                    "dir": { "type": "string", "description": "Optional root DIRECTORY (default cwd; never a file path)" },
                    "context": { "type": "integer", "description": "Lines of context around each match (default 2)" },
                    "include": { "type": "string", "description": "Only search files matching this glob, e.g. *.rs (default: every file the repository does not ignore)" },
                    "max_results": { "type": "integer", "description": "Max matches to show (default 50, or [tools] grep_max_results)" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
        if query.is_empty() {
            return Err(anyhow::anyhow!("grep_files: missing 'query'"));
        }
        let dir = args.get("dir").and_then(|v| v.as_str()).unwrap_or(".");
        // P2-42: the context window is unbounded user/model input. A giant value
        // (u64::MAX) overflowed `idx + context + 1` in debug and made every
        // displayed match read the whole file (x max_results) in release. Cap it
        // at a generous but finite window.
        let context = args
            .get("context")
            .and_then(|v| v.as_u64())
            .unwrap_or(2)
            .min(MAX_CONTEXT_LINES) as usize;
        let settings = ScanSettings::from_config();
        let max = args
            .get("max_results")
            .and_then(|v| v.as_u64())
            .map(|v| (v as usize).max(1))
            .unwrap_or_else(|| settings.max_results.max(1));
        let limits = settings.limits(max);

        let root = crate::sandbox::resolve_tool_dir(dir);
        // T-P2-36: a root that does not exist (or is a FILE) produced a walk
        // with no entries and therefore "no matches for ..." — the same answer
        // as a real search that found nothing. It is a mistake in the call.
        if !root.is_dir() {
            return Err(anyhow::anyhow!(
                "grep_files: `dir` is not a directory: {}. Pass the project directory (default: the workspace root).",
                root.display()
            ));
        }
        let root = root.canonicalize().unwrap_or(root);

        // v3.0.6 (T-P1-9): the `include` glob is validated BEFORE the walk, so a
        // malformed glob is an error instead of a search that quietly covered
        // every file.
        let include = args.get("include").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
        let include = if include.is_empty() { None } else { Some(include) };
        if let Some(pattern) = include {
            if let Err(e) = ignore::overrides::OverrideBuilder::new(&root)
                .add(pattern)
                .and_then(|b| b.build())
            {
                return Err(anyhow::anyhow!("grep_files: invalid 'include' glob {pattern:?}: {e}"));
            }
        }

        let mut matcher = matcher_for(query);
        let mut outcome = scan_with(&root, &matcher, limits, include);
        let mut plain_text_note: Option<&str> = if matcher.is_literal() {
            Some("searched as plain text: the query is not a valid regex")
        } else {
            None
        };
        if plain_text_note.is_none() && !outcome.timed_out && outcome.counted == 0 && has_meta(query)
        {
            // A valid regex that matched nothing may still be the literal text
            // the user typed: 'arr[0]' is a character class to the engine, but
            // it means the characters a-r-r-bracket in a code search. One retry
            // keeps the old behaviour from silently losing that hit.
            let literal = Matcher::Literal(query.to_string());
            let retry = scan_with(&root, &literal, limits, include);
            if retry.counted > 0 {
                matcher = literal;
                outcome = retry;
                plain_text_note =
                    Some("searched as plain text: no line matches as a regex, and the plain text does");
            }
        }
        let _ = &matcher;

        let mut body = String::new();
        let mut shown = 0usize;
        for hit in outcome.hits.iter() {
            if shown >= max {
                break;
            }
            // P25 task 3: three-channel output - each hit is path:line + a
            // snippet clipped at 200 chars so a wall of long lines can't flood
            // the context window.
            if context > 0 {
                if let Some(window) = context_window(&hit.path, hit.line, context) {
                    body.push_str(&format!("{}:{}:\n{}\n", hit.path.display(), hit.line, window));
                    shown += 1;
                    continue;
                }
            }
            body.push_str(&format!(
                "{}:{}: {}\n",
                hit.path.display(),
                hit.line,
                clip(&hit.text, 200).trim_end()
            ));
            shown += 1;
        }
        let mut out = if shown == 0 {
            format!("no matches for '{query}'\n")
        } else {
            format!("{shown} match(es) for '{query}':\n{body}")
        };
        if let Some(note) = plain_text_note {
            out.push_str(&format!("({note})\n"));
        }
        // T-P2-35: when `max_results` was as large as the counting ceiling, the
        // scan stopped AT the ceiling and `counted == shown`, so this note never
        // printed — the cap was silent and the result looked complete. A capped
        // count is always announced now, even when it adds no number.
        if outcome.counted > shown || outcome.count_capped {
            let extra = outcome.counted.saturating_sub(shown);
            if outcome.count_capped {
                out.push_str(&format!(
                    "... at least {extra} more match(es) not shown (the scan stopped counting at {} hits; raise [tools] grep_max_matches to count further)\n",
                    outcome.counted
                ));
            } else {
                out.push_str(&format!(
                    "... {extra} more match(es) not shown (raise max_results to see them)\n"
                ));
            }
        }
        if outcome.timed_out {
            out = format!("[{}]\n{out}", timeout_note(settings.timeout_secs));
        }
        if outcome.skipped_large > 0 {
            out.push_str(&format!(
                "(skipped {} file(s) larger than {} MiB: they were NOT read, so a match inside one is not shown.)\n",
                outcome.skipped_large,
                MAX_BYTES_PER_FILE / (1024 * 1024)
            ));
        }
        if outcome.skipped_binary > 0 {
            out.push_str(&format!(
                "(skipped {} binary/unreadable file(s): a NUL byte or UTF-16 text looks binary to this scanner, so a match inside one is not shown.)\n",
                outcome.skipped_binary
            ));
        }
        if outcome.depth_cut {
            out.push_str(&format!(
                "(depth limit {MAX_DEPTH} reached: subtrees deeper than {MAX_DEPTH} levels were NOT searched.)\n"
            ));
        }
        if outcome.skipped_credentials > 0 {
            out.push_str(&format!(
                "(skipped {} credential file(s): .env / id_rsa / *.pem / *.key are never searched, \
                 because their contents must not enter the model context. A missing hit here \
                 does not mean the value is absent — ask the user for the key name instead.)\n",
                outcome.skipped_credentials
            ));
        }
        Ok(out)
    }
}

/// find_symbol - locate a symbol's DEFINITION across the tree (functions,
/// classes, structs, traits, consts). Filters grep hits to definition-like
/// lines (a def keyword before the symbol). Symbol search.
pub struct FindSymbolTool;

impl Tool for FindSymbolTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "find_symbol".into(),
            description: "Find where a symbol is defined across the codebase. \
                Covers functions, classes, structs, traits and constants; returns file:line \
                for definition sites. Use this instead of grep when you need the declaration \
                of a name before editing it."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["symbol"],
                serde_json::json!({
                    "symbol": { "type": "string", "description": "Symbol name to find (e.g. parse_json, User, calculateTotal)" },
                    "dir": { "type": "string", "description": "Directory to search (default: current)" },
                    "max_results": { "type": "integer", "description": "Max results (default 30)" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let symbol = args.get("symbol").and_then(|v| v.as_str()).unwrap_or("");
        if symbol.is_empty() {
            return Err(anyhow::anyhow!("find_symbol: missing 'symbol'"));
        }
        let dir = args.get("dir").and_then(|v| v.as_str()).unwrap_or(".");
        let max = args.get("max_results").and_then(|v| v.as_u64()).unwrap_or(30) as usize;

        // v3.0.10: `grep_files` refuses a root that does not exist (T-P2-36);
        // the walker these two share took the same input and answered
        // "no definition found for 'x'" — a mistake in the call reported as a
        // fact about the code. Checked BEFORE the LSP branch as well: the
        // language server searches ITS root, not the `dir` the caller named, so
        // serving LSP hits for a bad `dir` is just as wrong an answer.
        let root = crate::sandbox::resolve_tool_dir(dir);
        if !root.is_dir() {
            return Err(anyhow::anyhow!(
                "find_symbol: `dir` is not a directory: {}. Pass the project directory (default: the workspace root).",
                root.display()
            ));
        }

        // W2: prefer LSP (exact, project-aware). Fall back to text search when
        // LSP is unavailable/disabled or yields nothing. Output shape is
        // identical either way (I8).
        if let Some(syms) = close_lsp::find_symbol(symbol) {
            if !syms.is_empty() {
                return Ok(format_symbols("definition", symbol, &syms, max));
            }
        }

        let root = crate::sandbox::resolve_tool_dir(dir);
        let root = root.canonicalize().unwrap_or(root);
        let settings = ScanSettings::from_config();
        let (matches, timed_out, count_capped, secs) =
            literal_hits(&root, symbol, settings.limits(settings.max_matches));

        // Keep only definition-like lines (a def keyword appears before the symbol).
        let def_keywords = [
            "fn ", "def ", "function ", "class ", "struct ", "trait ", "enum ", "interface ",
            "type ", "impl ", "const ", "let ", "var ", "pub ", "export ",
        ];
        let mut out = String::new();
        let mut shown = 0usize;
        // T-P2-37: `max` used to cut the list with no marker, so a truncated
        // symbol search read as "that is every definition there is".
        let mut suppressed = 0usize;
        for (path, line_no, line) in matches {
            if !is_definition_line(&line, symbol, &def_keywords) {
                continue;
            }
            if shown >= max {
                suppressed += 1;
                continue;
            }
            out.push_str(&format!("{}:{}: {}\n", path.display(), line_no, clip(&line, 200).trim_end()));
            shown += 1;
        }
        if out.is_empty() {
            out = format!("no definition found for '{symbol}'\n");
        } else {
            out = format!("{shown} definition(s) for '{symbol}':\n{out}");
            if suppressed > 0 {
                out.push_str(&format!("... {suppressed} more definition(s) not shown (raise max_results)\n"));
            }
        }
        if count_capped {
            out.push_str(&symbol_cap_note(&settings));
        }
        if timed_out {
            out = format!("[{}]\n{out}", timeout_note(secs));
        }
        Ok(out)
    }
}

/// find_references - locate where a symbol is USED (not where it's defined).
/// Filters text hits to non-definition lines (usages, imports, calls).
pub struct FindReferencesTool;

impl Tool for FindReferencesTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "find_references".into(),
            description: "Find where a symbol is used across the codebase. Covers imports, calls, \
                field accesses and type annotations; returns file:line for every usage site. \
                Use this BEFORE modifying a function/class to know the blast radius."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["symbol"],
                serde_json::json!({
                    "symbol": { "type": "string", "description": "Symbol name to find usages of (e.g. parse_json, User, calculateTotal)" },
                    "dir": { "type": "string", "description": "Directory to search (default: current)" },
                    "max_results": { "type": "integer", "description": "Max results (default 50)" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let symbol = args.get("symbol").and_then(|v| v.as_str()).unwrap_or("");
        if symbol.is_empty() {
            return Err(anyhow::anyhow!("find_references: missing 'symbol'"));
        }
        let dir = args.get("dir").and_then(|v| v.as_str()).unwrap_or(".");
        let max = args.get("max_results").and_then(|v| v.as_u64()).unwrap_or(50) as usize;

        // v3.0.10: same gate as find_symbol (and as grep_files, T-P2-36).
        let root = crate::sandbox::resolve_tool_dir(dir);
        if !root.is_dir() {
            return Err(anyhow::anyhow!(
                "find_references: `dir` is not a directory: {}. Pass the project directory (default: the workspace root).",
                root.display()
            ));
        }

        // W2: prefer LSP references (exact). Fall back to text search otherwise.
        if let Some(syms) = close_lsp::find_references(symbol) {
            if !syms.is_empty() {
                return Ok(format_symbols("usage reference", symbol, &syms, max));
            }
        }

        let root = crate::sandbox::resolve_tool_dir(dir);
        let root = root.canonicalize().unwrap_or(root);
        let settings = ScanSettings::from_config();
        let (matches, timed_out, count_capped, secs) =
            literal_hits(&root, symbol, settings.limits(settings.max_matches));

        // Definition keywords - lines where symbol is declared (skip these).
        let def_keywords = [
            "fn ", "def ", "function ", "class ", "struct ", "trait ", "enum ", "interface ",
            "type ", "impl ", "const ", "let ", "var ", "pub ", "export ",
        ];

        let mut out = String::new();
        let mut shown = 0usize;
        // T-P2-37: same silent cut as find_symbol.
        let mut suppressed = 0usize;
        for (path, line_no, line) in matches {
            // Skip definition lines - we want usages only.
            if is_definition_line(&line, symbol, &def_keywords) {
                continue;
            }
            if shown >= max {
                suppressed += 1;
                continue;
            }
            out.push_str(&format!("{}:{}: {}\n", path.display(), line_no, clip(&line, 200).trim_end()));
            shown += 1;
        }
        if out.is_empty() {
            out = format!("no usage references found for '{symbol}'\n");
        } else {
            out = format!("{shown} usage(s) of '{symbol}':\n{out}");
            if suppressed > 0 {
                out.push_str(&format!("... {suppressed} more usage(s) not shown (raise max_results)\n"));
            }
        }
        if count_capped {
            out.push_str(&symbol_cap_note(&settings));
        }
        if timed_out {
            out = format!("[{}]\n{out}", timeout_note(secs));
        }
        Ok(out)
    }
}

/// Does this line DECLARE the symbol rather than use it?
///
/// A definition keyword must end RIGHT at the symbol boundary, so
/// 'let foo = call(foo)' is not read as a declaration of foo; only 'fn foo',
/// 'def foo', 'let foo' (at the start of a declaration) count.
fn is_definition_line(line: &str, symbol: &str, def_keywords: &[&str]) -> bool {
    let lower = line.to_lowercase();
    let sym_lower = symbol.to_lowercase();
    let Some(pos) = lower.find(&sym_lower) else {
        return false;
    };
    let mut start = pos.saturating_sub(24);
    while start > 0 && !lower.is_char_boundary(start) {
        start -= 1;
    }
    let prefix = &lower[start..pos];
    let mut p = prefix;
    while let Some(c) = p.chars().last() {
        if c.is_whitespace() || c == '(' || c == '<' || c == ':' || c == ',' || c == '\t' {
            p = &p[..p.len() - c.len_utf8()];
        } else {
            break;
        }
    }
    def_keywords.iter().any(|k| {
        // 1) Direct match - covers "def " against prefix "def "
        if prefix.ends_with(k) {
            return true;
        }
        // 2) Trimmed prefix ends with trimmed keyword, with a whitespace
        //    boundary between them.
        let k_trim = k.trim_end();
        if p.ends_with(k_trim) && p.len() > k_trim.len() {
            let prev = p.as_bytes()[p.len() - k_trim.len() - 1];
            if prev == b' ' || prev == b'\t' || prev == b'\n' {
                return true;
            }
        }
        false
    })
}

/// P20 task 1: read the matched file again and render a context window around
/// 'line_no' (+/-context lines), each line clipped to 200 chars. Returns None
/// if the file can no longer be read.
fn context_window(path: &Path, line_no: usize, context: usize) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let content = crate::util::decode_text(&bytes);
    let all: Vec<&str> = content.lines().collect();
    if line_no == 0 || line_no > all.len() {
        return None;
    }
    let idx = line_no - 1;
    let lo = idx.saturating_sub(context);
    let hi = idx.saturating_add(context).saturating_add(1).min(all.len());
    let mut out = String::new();
    for (i, l) in all[lo..hi].iter().enumerate() {
        let lno = lo + i + 1;
        let marker = if lno == line_no { ">" } else { " " };
        out.push_str(&format!("{marker} {lno:>4} {}\n", clip(l, 200)));
    }
    Some(out)
}

/// P25 task 3: clip a line to 'cap' chars, keeping the head and tail.
fn clip(s: &str, cap: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= cap {
        return s.to_string();
    }
    let head: String = chars[..cap / 2].iter().collect();
    let tail: String = chars[chars.len() - cap / 2..].iter().collect();
    format!("{head}...<{} chars>...{tail}", chars.len() - cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_requires_query() {
        let t = GrepFilesTool;
        assert!(t.spec().parameters["required"].as_array().unwrap().contains(&serde_json::json!("query")));
    }

    #[test]
    fn clip_keeps_head_and_tail() {
        let long: String = "a".repeat(400);
        let out = clip(&long, 200);
        assert!(out.len() < 300, "must be clipped: {} chars", out.len());
        assert!(out.contains("...<"), "must contain clip marker");
        assert!(out.starts_with(&"a".repeat(100)));
        assert!(out.ends_with(&"a".repeat(100)));
        let short = "hi".to_string();
        assert_eq!(clip(&short, 200), short);
    }

    #[test]
    fn find_symbol_returns_definition_lines_only() {
        // Build a small tree with a def and a usage; find_symbol must return the
        // def site, not the usage.
        let dir = std::env::temp_dir().join(format!("close_findsym_{}_{}", std::process::id(), uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.py"), "def calculate_total(items):\n    return sum(items)\n\nresult = calculate_total([1,2])\n").unwrap();
        let out = FindSymbolTool.run(serde_json::json!({"dir": dir, "symbol": "calculate_total"})).unwrap();
        assert!(out.contains("a.py:1"), "should find the def at line 1: {out}");
        assert!(!out.contains("a.py:4"), "should NOT report the call at line 4: {out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// v3.0.10: T-P2-36 gave `grep_files` an "is not a directory" refusal, and
    /// the very same walker (`literal_hits`) serves `find_symbol` and
    /// `find_references` — but they kept the old behaviour: a `dir` that does
    /// not exist produced no hits, so the answer was "no definition found for
    /// 'x'". The model reads that as a fact about the code ("that symbol is not
    /// in this project") when it is a fact about the call. A missing root is
    /// refused instead, exactly like `grep_files`.
    #[test]
    fn a_missing_directory_is_a_mistake_not_an_empty_symbol_search() {
        let prev = std::env::var("CLOSE_LSP").ok();
        std::env::set_var("CLOSE_LSP", "0");
        let dir = std::env::temp_dir().join(format!("close_find_nodir_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("nope");
        let def = FindSymbolTool.run(serde_json::json!({
            "symbol": "anything",
            "dir": missing.to_string_lossy()
        }));
        let uses = FindReferencesTool.run(serde_json::json!({
            "symbol": "anything",
            "dir": missing.to_string_lossy()
        }));
        match prev {
            Some(v) => std::env::set_var("CLOSE_LSP", v),
            None => std::env::remove_var("CLOSE_LSP"),
        }
        for (tool, out) in [("find_symbol", def), ("find_references", uses)] {
            let err = out
                .expect_err(&format!("{tool} must refuse a root that does not exist"))
                .to_string();
            assert!(
                err.contains("is not a directory"),
                "{tool} must refuse a missing root, not answer 'nothing found': {err}"
            );
            assert!(
                !err.contains("no definition found") && !err.contains("no usage references"),
                "{tool} must not borrow the empty-result wording: {err}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// W2 DoD: with LSP disabled the tool output is the text-search behavior
    /// (unchanged); this also keeps the other tool tests deterministic.
    #[test]
    fn lsp_disabled_matches_text_search() {
        let prev = std::env::var("CLOSE_LSP").ok();
        std::env::set_var("CLOSE_LSP", "0");
        let dir = std::env::temp_dir().join(format!("close_find_lsp_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn calculate_total() {}\n").unwrap();
        let out = FindSymbolTool
            .run(serde_json::json!({"dir": dir.to_string_lossy(), "symbol": "calculate_total"}))
            .unwrap();
        match prev {
            Some(v) => std::env::set_var("CLOSE_LSP", v),
            None => std::env::remove_var("CLOSE_LSP"),
        }
        assert!(out.contains("calculate_total"), "{out}");
        assert!(out.contains("definition(s)"), "text-search header preserved: {out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// v3.0.6: the timeout prefix keeps its exact words (a card and a log line
    /// both show it), and the number in it is the configured one.
    #[test]
    fn timeout_note_keeps_the_old_wording() {
        assert_eq!(timeout_note(10), "scan timed out after 10s - results are partial");
        assert_eq!(timeout_note(3), "scan timed out after 3s - results are partial");
    }

    /// v3.0.6: the regex-or-text decision itself.
    #[test]
    fn a_malformed_regex_becomes_a_plain_text_query() {
        assert!(!matcher_for("fn \\w+\\s*\\(").is_literal(), "a real pattern stays a pattern");
        assert!(matcher_for("foo.bar(").is_literal(), "an unbalanced ( is plain text");
        assert!(matcher_for("a[b").is_literal(), "an unclosed [ is plain text");
    }

    /// T-P2-36: five input classes used to be dropped in silence (>8 MiB, a
    /// NUL byte, UTF-16, a depth cut, a root that is not a directory). The first
    /// four are counted and reported; the last is refused.
    #[test]
    fn skipped_inputs_are_counted_and_a_bad_root_is_refused() {
        let dir = std::env::temp_dir().join(format!("close_grep_skips_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "needle\n").unwrap();
        std::fs::write(dir.join("blob.bin"), b"needle\x00binary\n").unwrap();
        let out = GrepFilesTool
            .run(serde_json::json!({ "query": "needle", "dir": dir.to_string_lossy() }))
            .unwrap();
        assert!(out.contains("a.rs"), "{out}");
        assert!(out.contains("skipped 1 binary/unreadable file(s)"), "{out}");
        // A root that is not a directory is a mistake in the call, not a miss.
        let err = GrepFilesTool
            .run(serde_json::json!({ "query": "needle", "dir": dir.join("nope").to_string_lossy() }))
            .unwrap_err()
            .to_string();
        assert!(err.contains("is not a directory"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T-P0-3: grep_files used to read every file the walk reached and hand the
    /// matching lines back verbatim — a complete bypass of read_file's
    /// credential refusal (one query of `.` returned the private key).
    #[test]
    fn credential_files_are_never_searched_and_the_skip_is_reported() {
        let dir = std::env::temp_dir().join(format!("close_grep_cred_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("app.rs"), "let token = 1; // SENTINEL\n").unwrap();
        std::fs::write(dir.join(".env"), "OPENAI_API_KEY=sk-live-SENTINEL\n").unwrap();
        std::fs::write(dir.join("id_rsa"), "BEGIN SENTINEL\n").unwrap();
        std::fs::write(dir.join("tls.pem"), "CERT SENTINEL\n").unwrap();
        let out = GrepFilesTool
            .run(serde_json::json!({ "query": "SENTINEL", "dir": dir.to_string_lossy() }))
            .unwrap();
        assert!(out.contains("app.rs"), "the ordinary file must still be searched: {out}");
        assert!(out.contains("1 match(es)"), "only the ordinary file may match: {out}");
        assert!(!out.contains("sk-live-SENTINEL"), "the .env content leaked: {out}");
        assert!(!out.contains("BEGIN SENTINEL"), "the key file leaked: {out}");
        assert!(!out.contains("CERT SENTINEL"), "the .pem leaked: {out}");
        assert!(out.contains("skipped 3 credential file(s)"), "the skip must be visible: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T-P1-9: the `include` glob filters the walk instead of being dropped.
    #[test]
    fn include_glob_restricts_the_search() {
        let dir = std::env::temp_dir().join(format!("close_grep_inc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "needle\n").unwrap();
        std::fs::write(dir.join("b.txt"), "needle\n").unwrap();
        let out = GrepFilesTool
            .run(serde_json::json!({ "query": "needle", "dir": dir.to_string_lossy(), "include": "*.rs" }))
            .unwrap();
        assert!(out.contains("a.rs"), "{out}");
        assert!(!out.contains("b.txt"), "the glob must exclude the .txt file: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_definition_is_told_apart_from_a_call() {
        let kw = ["fn ", "def ", "let "];
        assert!(is_definition_line("fn parse_config() {}", "parse_config", &kw));
        assert!(!is_definition_line("let x = call(parse_config);", "parse_config", &kw));
    }
}

#[cfg(test)]
mod p2b_p2_tests {
    use super::*;

    /// P2-42: context was unbounded and idx + context + 1 overflowed.
    #[test]
    fn p2_42_context_window_saturates_at_usize_max() {
        let dir = std::env::temp_dir().join(format!("close_grep_p242_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f.txt");
        std::fs::write(&file, "line1\nline2\nline3\nneedle\nline5\n").unwrap();
        let window = context_window(&file, 4, usize::MAX);
        let _ = std::fs::remove_dir_all(&dir);
        let window = window.expect("the whole file is a valid window");
        assert!(window.contains("line1") && window.contains("line5"), "all lines around the match: {window}");
    }

    /// P2-42, tool path: a giant context value must be clamped, not panic.
    #[test]
    fn p2_42_grep_tool_clamps_an_enormous_context() {
        let dir = std::env::temp_dir().join(format!("close_grep_p242_tool_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut body = String::new();
        for i in 0..150 {
            body.push_str(&format!("line {i}\n"));
        }
        body.push_str("needle here\n");
        std::fs::write(dir.join("f.txt"), &body).unwrap();
        let out = GrepFilesTool
            .run(serde_json::json!({
                "query": "needle",
                "dir": dir.to_string_lossy(),
                "context": u64::MAX
            }))
            .expect("an enormous context is clamped, not a panic");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.contains("needle here"), "{out}");
    }

    /// P2-38 same family: scan_with is public and takes a caller-supplied
    /// Duration; Duration::MAX overflowed Instant + Duration and panicked.
    #[test]
    fn p2_38_same_family_scan_with_absurd_timeout_does_not_panic() {
        let dir = std::env::temp_dir().join(format!("close_grep_p238_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f.txt"), "a\nneedle\nb\n").unwrap();
        let limits = ScanLimits {
            keep: 10,
            max_matches: 100,
            timeout: std::time::Duration::MAX,
        };
        let outcome = scan_with(dir.as_path(), &Matcher::Literal("needle".to_string()), limits, None);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            outcome.hits.iter().any(|h| h.text.contains("needle")),
            "the scan must still find the hit: {:?}",
            outcome.hits.len()
        );
    }

    /// P2-41: find_symbol / find_references dropped literal_hits' count_capped
    /// flag, so a scan stopped at the counting ceiling looked complete (or
    /// answered "no definition found" with no hint).
    #[test]
    fn p2_41_symbol_tools_announce_the_count_ceiling() {
        let home = std::env::temp_dir().join(format!("close_grep_p241_home_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("config.toml"), "[tools]\ngrep_max_matches = 1\n").unwrap();
        let dir = home.join("proj");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("a.rs"),
            "fn target_alpha() {}\nfn target_beta() {}\n",
        )
        .unwrap();
        let prev_home = std::env::var_os("CLOSE_CODE_HOME");
        let prev_lsp = std::env::var_os("CLOSE_LSP");
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_LSP", "0");
        let sym = FindSymbolTool.run(serde_json::json!({
            "symbol": "target",
            "dir": dir.to_string_lossy()
        }));
        let refs = FindReferencesTool.run(serde_json::json!({
            "symbol": "target",
            "dir": dir.to_string_lossy()
        }));
        match prev_home {
            Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
            None => std::env::remove_var("CLOSE_CODE_HOME"),
        }
        match prev_lsp {
            Some(v) => std::env::set_var("CLOSE_LSP", v),
            None => std::env::remove_var("CLOSE_LSP"),
        }
        let _ = std::fs::remove_dir_all(&home);
        let sym = sym.expect("find_symbol runs");
        let refs = refs.expect("find_references runs");
        assert!(
            sym.contains("scan stopped counting at 1 hits"),
            "find_symbol must announce the count ceiling: {sym}"
        );
        assert!(
            refs.contains("scan stopped counting at 1 hits"),
            "find_references must announce the count ceiling: {refs}"
        );
    }
}
