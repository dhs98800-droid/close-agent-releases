//! Natural-language tool search -- let the model describe what it wants to do
//! instead of remembering tool names.
//!
//! Mirrors the reference implementation's `tool_search`: the model sees only a
//! narrow surface (see `tools::MODEL_EXPOSED_TOOLS`), while history, docs and
//! user speech usually mention a capability description ("read a file", "run
//! the tests") or an old hidden tool name. This module turns both kinds of
//! input into a rankable candidate list, so the model does not spin because it
//! cannot recall a name.
//!
//! Pure functions, zero IO: tool metadata is passed in by the caller (the
//! registry lives in `tool.rs` and the hidden-tool and alias tables live in
//! `tools/mod.rs`), so this module reads no global state and has no cache to
//! invalidate and no multi-thread write race.
//!
//! # Scoring
//!
//! Each query token hits on four dimensions, and the weights are summed in
//! lexicographic order, so "exact name > name prefix > name substring > tag >
//! description" can never be overturned by stacking lower signals:
//!
//! | Dimension | Weight per hit | Hit cap |
//! |---|---|---|
//! | Whole-name exact match | [`W_NAME_EXACT`] = 10000 | 1 |
//! | Name prefix | [`W_NAME_PREFIX`] = 1000 | 9 |
//! | Name substring | [`W_NAME_SUBSTR`] = 100 | 9 |
//! | Tag hit | [`W_TAG`] = 10 | 9 |
//! | Description hit | [`W_DESC`] = 1 | 9 |
//!
//! The cap keeps each level's total below one hit of the level above
//! (9x1000 < 10000, 9x100 < 1000, 9x10 < 100, 9x1 < 10); that is the whole
//! secret: sorting equals comparing `(exact, prefix, substr, tag, desc)`
//! position by position.
//!
//! **Stability**: equal scores sort by tool name ascending (byte-wise `str`
//! compare, locale-independent), so the same input gives the same result in
//! any process on any platform -- tests can assert the order directly.
//!
//! # Hidden-tool policy
//!
//! By default the result holds only exposed tools. Hidden tools (for example
//! `edit_file`, replaced by `apply_patch`) **never take** an exposed slot:
//! they are appended only after the exposed results when limit remains, and
//! only when they reach prefix strength (`score >= W_NAME_PREFIX`). They are
//! flagged [`Hit::hidden`] with [`Hit::replacement`] (from the caller's alias
//! table), so the model sees "this capability is now called X" instead of a
//! name that no longer exists. A hidden tool matched only weakly by its
//! description does not appear -- that is just talk about a concept and must
//! not lure the model into calling an unavailable tool.
//!
//! # Tokenization
//!
//! * ASCII letters/digits split on whitespace and punctuation and lowercase;
//!   single ASCII letters (`a`, `i`) are dropped as noise.
//! * CJK ideographs split into character bigrams ("read file" in CJK becomes
//!   the overlapping pairs); a single ideograph stays a one-char token.
//! * Every other non-ASCII character (emoji, ...) is its own one-character
//!   token, so symbols such as a rocket in a description can be searched;
//!   full-width punctuation is excluded by [`is_punct_like`] so it adds
//!   no noise.
//! * Tokens are deduplicated and capped at [`MAX_TOKENS`], bounding cost.

/// Weight of a whole-name exact match.
pub const W_NAME_EXACT: u32 = 10_000;
/// Weight of one name-prefix hit.
pub const W_NAME_PREFIX: u32 = 1_000;
/// Weight of one name-substring hit.
pub const W_NAME_SUBSTR: u32 = 100;
/// Weight of one tag hit.
pub const W_TAG: u32 = 10;
/// Weight of one description hit.
pub const W_DESC: u32 = 1;

/// Per-dimension hit cap, keeping 9x a lower level below 1x the level above.
const DIM_CAP: u32 = 9;

/// Maximum tokens per query (after deduplication).
pub const MAX_TOKENS: usize = 24;

/// Total length cap of [`format_hits`], in **characters** (not bytes), a first-order
/// approximation of visual width for mixed scripts, so multibyte characters are never split.
pub const MAX_FORMAT_CHARS: usize = 1200;

/// One hit line's purpose is the tool's complete first sentence. This constant
/// is the soft budget those sentences are kept inside by contract; a longer
/// sentence is still shown WHOLE — v4.0.1 never cuts a purpose into a fragment.
pub const MAX_DESCRIPTION_CHARS: usize = 96;

/// Hint shown to the model when nothing matches. It deliberately suggests
/// capability phrases rather than repeating tool names: not remembering the
/// name is why this module exists.
pub const NO_MATCH_HINT: &str = "No matching tools. Try describing the capability: \
read a file, edit code, run tests, search the web, commit changes.";

/// Searchable metadata of one registered tool.
///
/// Assembled by the caller from `ToolSpec`, the tag table and the exposed surface;
/// this module holds no registry and does not care how a tool executes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolMeta {
    /// Registered name, e.g. `read_file`. Matched case-insensitively.
    pub name: String,
    /// Tool description. Substring hits only, never tokenized, so long text never slows search.
    pub description: String,
    /// Capability tags, e.g. `read` / `test` / `web`. Rank above description hits.
    pub tags: Vec<String>,
    /// Whether the tool is on the model-visible surface (`tools::MODEL_EXPOSED_TOOLS`).
    pub exposed: bool,
}

/// One search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// Tool name.
    pub name: String,
    /// Original description (untruncated; truncation only happens in [`format_hits`]).
    pub description: String,
    /// See the weight table in the module docs; higher ranks first.
    pub score: u32,
    /// The tool is not on the exposed surface: understand it, do not call it.
    pub hidden: bool,
    /// Suggested replacement for a hidden tool (from the caller alias table); `None`
    /// means no alias, so `tool_help` should be used to look up the current list.
    pub replacement: Option<String>,
}

/// Search `tools` by natural-language `query`, returning at most `limit` results.
///
/// * An empty query (only punctuation or whitespace) returns an empty `Vec` and
///   **never** degrades to a full listing: the system-prompt index already does
///   that, and degrading here would only waste context.
/// * Only exposed tools are returned; hidden tools are appended by the module
///   rules (with `hidden` and `replacement`) and never displace exposed hits.
/// * `limit == 0` returns nothing.
/// * Ties sort by name ascending; results are reproducible.
/// * No match returns an empty `Vec`; [`format_hits`] supplies [`NO_MATCH_HINT`].
///
/// `aliases` is the `(old name, new name)` alias table (same shape as
/// `tools::TOOL_ALIASES`); it only fills `replacement` for hidden hits and
/// does not affect scoring.
pub fn search(query: &str, tools: &[ToolMeta], aliases: &[(&str, &str)], limit: usize) -> Vec<Hit> {
    if limit == 0 {
        return Vec::new();
    }
    let tokens = tokenize(query);
    if tokens.is_empty() {
        return Vec::new();
    }
    let normalized = normalize_query(query);

    let mut exposed: Vec<Hit> = Vec::new();
    let mut hidden: Vec<Hit> = Vec::new();

    for tool in tools {
        if tool.name.trim().is_empty() {
            continue;
        }
        let score = score_tool(&tokens, &normalized, tool);
        if score == 0 {
            continue;
        }
        if tool.exposed {
            exposed.push(Hit {
                name: tool.name.clone(),
                description: tool.description.clone(),
                score,
                hidden: false,
                replacement: None,
            });
        } else {
            hidden.push(Hit {
                name: tool.name.clone(),
                description: tool.description.clone(),
                score,
                hidden: true,
                replacement: replacement_for(&tool.name, aliases),
            });
        }
    }

    sort_hits(&mut exposed);
    sort_hits(&mut hidden);

    let mut out: Vec<Hit> = exposed.into_iter().take(limit).collect();
    for hit in hidden {
        if out.len() >= limit {
            break;
        }
        // Weak hits do not count: talking about a concept must not lure the model into a hidden tool.
        if hit.score < W_NAME_PREFIX {
            continue;
        }
        if out.iter().any(|taken| taken.name == hit.name) {
            continue;
        }
        out.push(hit);
    }
    out
}

/// Render hits as multi-line text for the model: one tool per line, shaped
/// `name — description`, with the description kept within [`MAX_DESCRIPTION_CHARS`]
/// characters and the whole within [`MAX_FORMAT_CHARS`] characters.
///
/// An empty list returns [`NO_MATCH_HINT`] rather than an empty string, so the
/// caller can paste the value into a tool result and the model still learns what
/// to do next. Length counts characters and never cuts a Unicode scalar; a
/// line that does not fit is omitted entirely, never halved.
pub fn format_hits(hits: &[Hit]) -> String {
    if hits.is_empty() {
        return NO_MATCH_HINT.to_string();
    }
    let mut body = String::new();
    let mut used = 0usize;
    for hit in hits {
        let line = render_line(hit);
        let line_chars = line.chars().count();
        let projected = used + line_chars + usize::from(!body.is_empty());
        if projected > MAX_FORMAT_CHARS {
            // v4.0.1: never cut a line mid-sentence. When even the first line
            // is over the soft cap it is still returned whole so the model
            // keeps one complete purpose sentence; later lines are omitted.
            if body.is_empty() {
                body.push_str(&line);
            }
            break;
        }
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&line);
        used = projected;
    }
    body
}

/// Render one hit as a single line.
fn render_line(hit: &Hit) -> String {
    let desc = clean_description(&hit.description);
    let mut line = String::with_capacity(hit.name.len() + desc.len() + 24);
    line.push_str(&hit.name);
    line.push_str(" — ");
    line.push_str(&desc);
    if hit.hidden {
        match &hit.replacement {
            Some(target) => {
                line.push_str(" (hidden; use ");
                line.push_str(target);
                line.push_str(" instead)");
            }
            None => line.push_str(" (hidden; call tool_help for the current list)"),
        }
    }
    line
}

/// Score: sum hits of `tokens` in name/tags/description using the module weights.
fn score_tool(tokens: &[String], normalized: &str, tool: &ToolMeta) -> u32 {
    let name = tool.name.to_ascii_lowercase();
    let name_key = normalize_query(&tool.name);
    let desc = tool.description.to_lowercase();
    let tags: Vec<String> = tool.tags.iter().map(|t| t.to_lowercase()).collect();

    let exact = u32::from(!normalized.is_empty() && name_key == normalized);
    let mut prefix = 0u32;
    let mut substr = 0u32;
    let mut tag_hits = 0u32;
    let mut desc_hits = 0u32;

    for token in tokens {
        if name.starts_with(token.as_str()) {
            prefix += 1;
        } else if name.contains(token.as_str()) {
            substr += 1;
        }
        if tags
            .iter()
            .any(|tag| tag == token || tag.contains(token.as_str()))
        {
            tag_hits += 1;
        }
        if desc.contains(token.as_str()) {
            desc_hits += 1;
        }
    }

    W_NAME_EXACT * exact
        + W_NAME_PREFIX * prefix.min(DIM_CAP)
        + W_NAME_SUBSTR * substr.min(DIM_CAP)
        + W_TAG * tag_hits.min(DIM_CAP)
        + W_DESC * desc_hits.min(DIM_CAP)
}

/// Ties sort by name ascending: the order depends on neither input order nor stability.
fn sort_hits(hits: &mut [Hit]) {
    hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.name.cmp(&b.name)));
}

/// Find a replacement in the alias table; `eq_ignore_ascii_case` lets an old name
/// with wrong case still point at the right new name.
fn replacement_for(name: &str, aliases: &[(&str, &str)]) -> Option<String> {
    aliases
        .iter()
        .find(|(old, _)| old.eq_ignore_ascii_case(name))
        .map(|(_, new)| (*new).to_string())
}

/// Whole-query form: keep only alphanumerics and CJK ideographs, lowercased. So
/// `read_file`, `read file` and `READ-FILE` all normalize to `readfile` and an
/// exact hit never misses because of separator style.
fn normalize_query(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric() || is_cjk(*c))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Description cleaning: collapse newlines and repeated whitespace (one tool
/// per line), then keep the COMPLETE first sentence. v4.0.1: never cut a
/// sentence into a fragment — the model must read what the tool does.
fn clean_description(raw: &str) -> String {
    crate::tool_docs::first_sentence(raw)
}

/// Truncate by character (not byte) so multibyte scalars are never cut.
fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Is this a CJK ideograph (including extensions A/B and compatibility)? Only
/// these get bigrams: they carry no spaces, and bigrams are the most useful split.
fn is_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{2A6DF}'
    )
}

/// Punctuation-like characters: ASCII punctuation plus common full-width punctuation.
/// They carry no search meaning and would only cause false hits in descriptions.
fn is_punct_like(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(
            c,
            '\u{ff0c}' | '\u{3002}'
                | '\u{3001}'
                | '\u{ff1b}'
                | '\u{ff1a}'
                | '\u{ff01}'
                | '\u{ff1f}'
                | '\u{ff08}'
                | '\u{ff09}'
                | '\u{3010}'
                | '\u{3011}'
                | '\u{300a}'
                | '\u{300b}'
                | '\u{300c}'
                | '\u{300d}'
                | '\u{300e}'
                | '\u{300f}'
                | '\u{2026}'
                | '\u{2014}'
                | '\u{2013}'
                | '\u{b7}'
                | '\u{ff5e}'
                | '\u{ff0d}'
                | '\u{201c}'
                | '\u{201d}'
                | '\u{2018}'
                | '\u{2019}'
                | '\u{3000}'
        )
}

/// Tokenize per the module docs. Returns deduplicated tokens in order of appearance.
fn tokenize(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut buf: Vec<char> = Vec::new();
    let mut kind: Option<BufKind> = None;

    for c in query.chars() {
        let next = if is_cjk(c) {
            Some(BufKind::Cjk)
        } else if c.is_alphanumeric() {
            Some(BufKind::Word)
        } else {
            None
        };

        match next {
            Some(next_kind) => {
                if kind != Some(next_kind) {
                    if let Some(prev) = kind {
                        flush_buf(&mut buf, prev, &mut out);
                    }
                    kind = Some(next_kind);
                }
                buf.push(c);
            }
            None => {
                if let Some(prev) = kind {
                    flush_buf(&mut buf, prev, &mut out);
                    kind = None;
                }
                // Non-ASCII symbols (emoji) become their own token: a symbol in a
                // description should be searchable, not silently swallowed.
                if !c.is_ascii() && !c.is_whitespace() && !is_punct_like(c) {
                    push_unique(&mut out, c.to_string());
                }
            }
        }
        if out.len() >= MAX_TOKENS {
            return out;
        }
    }
    if let Some(k) = kind {
        flush_buf(&mut buf, k, &mut out);
    }
    out.truncate(MAX_TOKENS);
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BufKind {
    Word,
    Cjk,
}

/// Flush the buffered word or run into tokens.
fn flush_buf(buf: &mut Vec<char>, kind: BufKind, out: &mut Vec<String>) {
    match kind {
        BufKind::Word => {
            let word: String = buf.iter().collect::<String>().to_lowercase();
            // A single ASCII letter is noise (a or i would hit everything).
            if word.chars().count() >= 2 {
                push_unique(out, word);
            }
        }
        BufKind::Cjk => {
            if buf.len() == 1 {
                push_unique(out, buf[0].to_string());
            } else {
                // len is known >= 2, so windows(2) never slices empty.
                for pair in buf.windows(2) {
                    push_unique(out, pair.iter().collect::<String>());
                }
            }
        }
    }
    buf.clear();
}

fn push_unique(out: &mut Vec<String>, token: String) {
    if token.is_empty() || out.len() >= MAX_TOKENS {
        return;
    }
    if !out.iter().any(|seen| *seen == token) {
        out.push(token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, desc: &str, tags: &[&str], exposed: bool) -> ToolMeta {
        ToolMeta {
            name: name.to_string(),
            description: desc.to_string(),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            exposed,
        }
    }

    fn corpus() -> Vec<ToolMeta> {
        vec![
            tool(
                "read_file",
                "\u{8bfb}\u{53d6}\u{6587}\u{4ef6}\u{5185}\u{5bb9}\u{ff0c}\u{6309}\u{884c}\u{8fd4}\u{56de}",
                &["read", "file", "io"],
                true,
            ),
            tool(
                "grep_files",
                "\u{5728}\u{4ed3}\u{5e93}\u{4e2d}\u{641c}\u{7d22}\u{6587}\u{672c}\u{6216}\u{6b63}\u{5219}",
                &["search", "grep"],
                true,
            ),
            tool(
                "run_shell",
                "\u{8fd0}\u{884c} shell \u{547d}\u{4ee4}\u{4e0e}\u{6d4b}\u{8bd5}",
                &["run", "shell", "test"],
                true,
            ),
            tool(
                "apply_patch",
                "\u{5199}\u{5165}\u{6216}\u{7f16}\u{8f91}\u{6587}\u{4ef6}\u{ff0c}\u{591a}\u{6587}\u{4ef6}\u{591a}\u{5757}\u{8865}\u{4e01}",
                &["write", "edit", "patch"],
                true,
            ),
            tool("write_file", "\u{521b}\u{5efa}\u{6587}\u{4ef6}\u{5e76}\u{5199}\u{5165}\u{5185}\u{5bb9}", &["write", "file"], true),
            tool("fetch_page", "\u{8bfb}\u{53d6}\u{7f51}\u{9875}\u{5e76}\u{62bd}\u{53d6}\u{6b63}\u{6587}", &["web", "http"], true),
            // Hidden: old names, aliased to new tools.
            tool("edit_file", "\u{7f16}\u{8f91}\u{6587}\u{4ef6}\u{ff08}\u{65e7}\u{540d}\u{ff09}", &["edit"], false),
            tool("smart_test", "\u{667a}\u{80fd}\u{8fd0}\u{884c}\u{6d4b}\u{8bd5}", &["test"], false),
            tool("legacy_scan", "\u{65e7}\u{7248}\u{626b}\u{63cf}\u{5668}\u{ff0c}\u{5df2}\u{88ab}\u{79fb}\u{9664}", &["scan"], false),
        ]
    }

    fn aliases() -> Vec<(&'static str, &'static str)> {
        vec![("edit_file", "apply_patch"), ("smart_test", "run_shell")]
    }

    fn names(hits: &[Hit]) -> Vec<String> {
        hits.iter().map(|h| h.name.clone()).collect()
    }

    #[test]
    fn exact_name_ranks_first() {
        let hits = search("read_file", &corpus(), &aliases(), 10);
        assert_eq!(hits.first().map(|h| h.name.as_str()), Some("read_file"));
    }

    #[test]
    fn name_prefix_beats_description() {
        // the run prefix hits run_shell; other tools only graze description/tag.
        let hits = search("run", &corpus(), &aliases(), 10);
        assert_eq!(hits.first().map(|h| h.name.as_str()), Some("run_shell"));
    }

    #[test]
    fn tag_match_is_found() {
        let hits = search("io", &corpus(), &aliases(), 10);
        assert_eq!(names(&hits), vec!["read_file".to_string()]);
    }

    #[test]
    fn description_match_is_found() {
        let hits = search("\u{6b63}\u{5219}", &corpus(), &aliases(), 10);
        assert_eq!(names(&hits), vec!["grep_files".to_string()]);
    }

    #[test]
    fn chinese_bigram_matches_description() {
        // The three CJK bigrams of "read file" all appear in the read_file description here.
        let hits = search("\u{8bfb}\u{53d6}\u{6587}\u{4ef6}", &corpus(), &aliases(), 10);
        assert_eq!(hits.first().map(|h| h.name.as_str()), Some("read_file"));
        assert!(
            hits.iter().any(|h| h.name == "apply_patch"),
            "the shared bigram should also match weakly: {:?}",
            names(&hits)
        );
    }

    #[test]
    fn mixed_chinese_and_english() {
        let hits = search("\u{8fd0}\u{884c} test", &corpus(), &aliases(), 10);
        assert_eq!(hits.first().map(|h| h.name.as_str()), Some("run_shell"));
    }

    #[test]
    fn matching_is_case_insensitive() {
        let upper = search("RUN_SHELL", &corpus(), &aliases(), 10);
        let lower = search("run_shell", &corpus(), &aliases(), 10);
        assert_eq!(names(&upper), names(&lower));
        assert_eq!(upper.first().map(|h| h.name.as_str()), Some("run_shell"));
    }

    #[test]
    fn equal_scores_are_sorted_by_name() {
        let tools = vec![
            tool("b_alpha", "alpha beta", &[], true),
            tool("a_alpha", "alpha beta", &[], true),
            tool("c_alpha", "alpha beta", &[], true),
        ];
        let hits = search("beta", &tools, &[], 10);
        assert_eq!(
            names(&hits),
            vec![
                "a_alpha".to_string(),
                "b_alpha".to_string(),
                "c_alpha".to_string()
            ]
        );
    }

    #[test]
    fn limit_truncates_results() {
        let hits = search("\u{6587}\u{4ef6}", &corpus(), &aliases(), 2);
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn zero_limit_returns_nothing() {
        assert!(search("read_file", &corpus(), &aliases(), 0).is_empty());
    }

    #[test]
    fn empty_query_never_returns_everything() {
        assert!(search("", &corpus(), &aliases(), 50).is_empty());
        assert!(search("   ", &corpus(), &aliases(), 50).is_empty());
        assert!(search("!!! \u{ff0c}\u{3002}", &corpus(), &aliases(), 50).is_empty());
    }

    #[test]
    fn no_match_returns_empty_and_hint_text() {
        let hits = search("zzzz-nothing-here", &corpus(), &aliases(), 10);
        assert!(hits.is_empty());
        let text = format_hits(&hits);
        assert_eq!(text, NO_MATCH_HINT);
        assert!(text.contains("read a file"), "the hint must give capability examples: {text}");
    }

    #[test]
    fn hidden_hit_is_flagged_with_replacement() {
        let hits = search("edit_file", &corpus(), &aliases(), 10);
        let hidden = hits
            .iter()
            .find(|h| h.name == "edit_file")
            .expect("the old name should be found");
        assert!(hidden.hidden, "a hidden tool must be flagged");
        assert_eq!(hidden.replacement.as_deref(), Some("apply_patch"));
        let text = format_hits(&hits);
        assert!(text.contains("hidden"), "{text}");
        assert!(text.contains("apply_patch"), "{text}");
    }

    #[test]
    fn hidden_without_alias_points_at_tool_help() {
        let hits = search("legacy_scan", &corpus(), &aliases(), 10);
        let hidden = hits
            .iter()
            .find(|h| h.name == "legacy_scan")
            .expect("a hidden tool without alias should also be found");
        assert!(hidden.hidden);
        assert_eq!(hidden.replacement, None);
        let text = format_hits(&hits);
        assert!(text.contains("tool_help"), "{text}");
    }

    #[test]
    fn hidden_never_displaces_an_exposed_hit() {
        let hits = search("edit_file", &corpus(), &aliases(), 1);
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].hidden, "a hidden tool must not take an exposed slot");
    }

    #[test]
    fn weak_hidden_match_is_not_appended() {
        // smart_test matches only in the description, below prefix strength.
        let hits = search("\u{667a}\u{80fd}", &corpus(), &aliases(), 10);
        assert!(
            !hits.iter().any(|h| h.name == "smart_test"),
            "a weakly matched hidden tool must not appear: {:?}",
            names(&hits)
        );
    }

    #[test]
    fn format_is_one_line_per_hit() {
        let hits = search("\u{6587}\u{4ef6}", &corpus(), &aliases(), 10);
        assert!(!hits.is_empty());
        let text = format_hits(&hits);
        assert_eq!(text.lines().count(), hits.len());
        for hit in &hits {
            assert!(
                text.contains(&format!("{} — ", hit.name)),
                "each line should start with the name and a separator"
            );
        }
    }

    #[test]
    fn format_respects_total_char_budget() {
        let hits: Vec<Hit> = (0..40)
            .map(|i| Hit {
                name: format!("very_long_tool_name_number_{i}_padding_padding"),
                description: "\u{63cf}\u{8ff0}".repeat(120),
                score: 10,
                hidden: false,
                replacement: None,
            })
            .collect();
        let text = format_hits(&hits);
        assert!(
            text.chars().count() <= MAX_FORMAT_CHARS,
            "total length {} exceeds the cap",
            text.chars().count()
        );
        assert!(!text.is_empty(), "the first complete line must be kept");
    }

    #[test]
    fn description_keeps_the_complete_first_sentence() {
        // v4.0.1: a hit line carries the tool's first complete sentence. The
        // old behaviour cut at 60 chars with an ellipsis, leaving fragments
        // that did not say what the tool does.
        let hits = vec![Hit {
            name: "read_file".to_string(),
            description: "Read a local file and return its contents. Supports line ranges and binary mode."
                .to_string(),
            score: 1,
            hidden: false,
            replacement: None,
        }];
        let text = format_hits(&hits);
        let desc = text.split(" — ").nth(1).expect("every line has a ` — ` separator");
        assert_eq!(desc, "Read a local file and return its contents.");
        assert!(!desc.ends_with('…'), "never an ellipsis fragment: {desc}");

        // A sentence longer than the soft budget is still returned WHOLE:
        // one complete description beats a cut that tells the model nothing.
        let long = "x".repeat(200) + ".";
        let hits = vec![Hit {
            name: "big_desc".to_string(),
            description: long.clone(),
            score: 1,
            hidden: false,
            replacement: None,
        }];
        let text = format_hits(&hits);
        let desc = text.split(" — ").nth(1).expect("separator");
        assert_eq!(desc, long, "a long first sentence must stay whole: {desc}");
    }

    #[test]
    fn description_newlines_are_flattened() {
        let hits = vec![Hit {
            name: "multi".to_string(),
            description: "\u{7b2c}\u{4e00}\u{884c}\n\u{7b2c}\u{4e8c}\u{884c}\t\u{7b2c}\u{4e09}\u{884c}".to_string(),
            score: 1,
            hidden: false,
            replacement: None,
        }];
        let text = format_hits(&hits);
        assert_eq!(text.lines().count(), 1, "newlines must be flattened: {text}");
    }

    #[test]
    fn unicode_descriptions_match() {
        let tools = vec![tool("cafe_tool", "\u{8bfb}\u{53d6} caf\u{e9} \u{914d}\u{7f6e}", &["unicode"], true)];
        let hits = search("CAFÉ", &tools, &[], 10);
        assert_eq!(hits.len(), 1, "accented letters must match case-insensitively");
    }

    #[test]
    fn emoji_in_description_is_searchable() {
        let tools = vec![tool("rocket", "\u{1f680} deploy \u{53d1}\u{5e03}\u{6784}\u{5efa}", &["deploy"], true)];
        let hits = search("🚀", &tools, &[], 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "rocket");
        assert!(format_hits(&hits).contains("🚀"));
    }

    #[test]
    fn exact_beats_prefix_for_aliased_names() {
        let tools = vec![
            tool("write_file", "\u{521b}\u{5efa}\u{6587}\u{4ef6}", &["write"], true),
            tool("write_many", "\u{6279}\u{91cf}\u{521b}\u{5efa}\u{6587}\u{4ef6}", &["write"], true),
        ];
        let hits = search("write_file", &tools, &[], 10);
        assert_eq!(hits.first().map(|h| h.name.as_str()), Some("write_file"));
        assert_eq!(
            names(&hits),
            vec!["write_file".to_string(), "write_many".to_string()]
        );
    }

    #[test]
    fn tokenizer_bigrams_dedup_and_caps() {
        let tokens = tokenize("\u{8bfb}\u{53d6}\u{6587}\u{4ef6}\u{ff0c}\u{8bfb}\u{53d6}\u{6587}\u{4ef6}");
        assert!(tokens.contains(&"\u{8bfb}\u{53d6}".to_string()));
        assert!(tokens.contains(&"\u{6587}\u{4ef6}".to_string()));
        let mut unique = tokens.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), tokens.len(), "tokens must be deduplicated: {tokens:?}");

        let long = "a b c d e f g h i j k l m n o p q r s t u v w x y z alpha";
        assert!(tokenize(long).len() <= MAX_TOKENS);
    }
}
