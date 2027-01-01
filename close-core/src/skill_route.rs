//! v4.1.0 — automatic skill routing ("smart skills").
//!
//! The skill catalog (skill_pack.rs) tells the model which procedures exist;
//! historically nothing made the model LOOK at it, and a Chinese request could
//! never match an English SKILL.md description. This module closes that gap
//! with a deterministic, local, dependency-free router:
//!
//!   * score every installed skill against the user's input using the skill
//!     name, optional `triggers`/`tags` frontmatter and a small bilingual
//!     (Chinese -> English) alias table, with ASCII word-boundary matching so
//!     short triggers ("go") never fire inside unrelated words ("good");
//!   * when a skill clears the threshold, plan_turn_with_index builds ONE
//!     neutral context message (mode = "hint", the default) listing the
//!     matched skill packs and pointing at `use_skill(name)` for their full
//!     instructions; the loop itself keeps the catalog in the system prompt
//!     and leaves the choice to the model;
//!   * mode = "auto" also includes the body of the best matching skill in that
//!     message, so the pack can be read without a second call;
//!   * mode = "off" (or `enabled = false`) disables routing entirely;
//!   * `missed_skill_reminder` builds one optional note that a matched pack's
//!     full instructions are available through `use_skill`; it is never a
//!     loop and never an order.
//!
//! Everything here is platform-neutral, pure in-memory logic plus SkillIndex's
//! local directory scan: no network, no cloud, no new dependency. Model-visible
//! templates are English-only.

use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::skill_pack::{SkillIndex, SkillPack};

/// How the router acts on a match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillRouteMode {
    /// No routing at all (catalog still ships in the system prompt).
    Off,
    /// Inject a context hint telling the model to call use_skill(name).
    Hint,
    /// Inject the hint AND the loaded body of the best matching skill.
    Auto,
}

/// User config for skill routing. Lives under `[skills]` in config.toml.
/// Every field has a default, so an older config file parses unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillRouteConfig {
    /// Master switch. Default true.
    #[serde(default = "default_skill_enabled")]
    pub enabled: bool,
    /// "hint" (default) | "auto" | "off". Unknown values fall back to "hint".
    #[serde(default = "default_skill_mode")]
    pub mode: String,
    /// Minimum relevance score for a match. Default 1.5. Weak signals
    /// (description/when_to_use words alone) cap at 1.0, so they can never
    /// trigger a skill by themselves at the default threshold.
    #[serde(default = "default_skill_threshold")]
    pub threshold: f32,
    /// Maximum number of skills named in one routing hint. Default 2.
    #[serde(default = "default_skill_max_matches")]
    pub max_matches: usize,
    /// Add ONE light reminder when the model acts without loading a matched
    /// skill. Default true.
    #[serde(default = "default_skill_remind")]
    pub remind_on_skip: bool,
    /// In "auto" mode, cap the auto-loaded body at this many characters
    /// (0 = default). Default 24_000.
    #[serde(default = "default_skill_auto_max_chars")]
    pub auto_load_max_chars: usize,
}

fn default_skill_enabled() -> bool {
    true
}
fn default_skill_mode() -> String {
    "hint".to_string()
}
fn default_skill_threshold() -> f32 {
    DEFAULT_SKILL_THRESHOLD
}
fn default_skill_max_matches() -> usize {
    2
}
fn default_skill_remind() -> bool {
    true
}
fn default_skill_auto_max_chars() -> usize {
    24_000
}

/// Default relevance threshold. Chosen so a single name-token hit (1.0) or
/// description overlap alone (<= 1.0) cannot fire; a trigger (3.0), tag (1.5),
/// full skill name (4.0) or all name tokens (3.0) is required, or a practical
/// combination such as one name token plus matching description words.
pub const DEFAULT_SKILL_THRESHOLD: f32 = 1.5;

impl Default for SkillRouteConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: default_skill_mode(),
            threshold: DEFAULT_SKILL_THRESHOLD,
            max_matches: 2,
            remind_on_skip: true,
            auto_load_max_chars: default_skill_auto_max_chars(),
        }
    }
}

impl SkillRouteConfig {
    /// Parse the configured mode. "off"/"none"/"disabled" -> Off;
    /// "auto"/"load" -> Auto; anything else (including "hint") -> Hint.
    pub fn route_mode(&self) -> SkillRouteMode {
        if !self.enabled {
            return SkillRouteMode::Off;
        }
        match self.mode.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "disabled" | "false" | "0" => SkillRouteMode::Off,
            "auto" | "load" | "autoload" => SkillRouteMode::Auto,
            _ => SkillRouteMode::Hint,
        }
    }

    /// Clamp values into their documented range so a typo cannot turn the
    /// router into a context bomb.
    pub fn sanitized(&self) -> Self {
        let mut c = self.clone();
        if !c.threshold.is_finite() || c.threshold <= 0.0 {
            c.threshold = DEFAULT_SKILL_THRESHOLD;
        }
        c.threshold = c.threshold.clamp(0.5, 10.0);
        c.max_matches = c.max_matches.clamp(1, 5);
        if c.auto_load_max_chars == 0 {
            c.auto_load_max_chars = default_skill_auto_max_chars();
        }
        c.auto_load_max_chars = c.auto_load_max_chars.clamp(1_000, 200_000);
        c
    }
}

/// One matched skill.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillMatch {
    pub name: String,
    pub score: f32,
    pub reasons: Vec<&'static str>,
}

/// What the loop should do for a turn.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SkillTurnPlan {
    /// Names of matched skills, best first.
    pub matched: Vec<String>,
    /// Model-visible context message to append to the turn (English-only).
    /// None when nothing matched, routing is off, or input is empty.
    pub context: Option<String>,
    /// True when the plan already includes a loaded skill body (auto mode),
    /// so the loop must not send the "you forgot use_skill" reminder.
    pub auto_loaded: bool,
}

impl SkillTurnPlan {
    pub fn is_empty(&self) -> bool {
        self.matched.is_empty() && self.context.is_none()
    }
}

/// Bilingual keyword expansion (Chinese term -> English words used by skill
/// metadata). Deliberately small and local: it bridges the common cases where
/// a Chinese request meets an English SKILL.md description/trigger list. User
/// packs can also declare their own Chinese triggers directly.
const BILINGUAL_ALIASES: &[(&str, &[&str])] = &[
    ("\u{5ba1}\u{67e5}", &["review"]),
    ("\u{8bc4}\u{5ba1}", &["review"]),
    ("\u{4ee3}\u{7801}\u{5ba1}\u{67e5}", &["review", "code"]),
    ("\u{4ee3}\u{7801}\u{8bc4}\u{5ba1}", &["review", "code"]),
    ("\u{68c0}\u{67e5}\u{4ee3}\u{7801}", &["review", "code"]),
    ("\u{5ba1}\u{67e5}\u{4ee3}\u{7801}", &["review", "code"]),
    ("\u{6587}\u{6863}", &["document"]),
    ("\u{8868}\u{683c}", &["spreadsheet", "excel"]),
    ("\u{7535}\u{5b50}\u{8868}\u{683c}", &["spreadsheet", "excel"]),
    ("\u{5e7b}\u{706f}\u{7247}", &["presentation", "slides"]),
    ("\u{6f14}\u{793a}\u{6587}\u{7a3f}", &["presentation", "slides"]),
    ("\u{6f14}\u{793a}", &["presentation", "slides"]),
    ("\u{8f6c}\u{6362}", &["convert"]),
    ("\u{8f6c}\u{6210}", &["convert"]),
    ("\u{5bfc}\u{51fa}", &["convert", "export"]),
    ("\u{6e32}\u{67d3}", &["render"]),
    ("\u{91cd}\u{7b97}", &["recalculate"]),
    ("\u{5de5}\u{4f5c}\u{7c3f}", &["workbook", "spreadsheet"]),
    ("\u{529e}\u{516c}", &["office"]),
    ("\u{9879}\u{76ee}", &["project"]),
    ("\u{811a}\u{624b}\u{67b6}", &["scaffold", "forge", "project"]),
    ("\u{642d}\u{5efa}", &["scaffold", "forge", "create"]),
    ("\u{521d}\u{59cb}\u{5316}", &["init", "scaffold"]),
    ("\u{6d4b}\u{8bd5}", &["test"]),
    ("\u{8c03}\u{8bd5}", &["debug"]),
    ("\u{4fee}\u{590d}", &["fix"]),
    ("\u{91cd}\u{6784}", &["refactor"]),
    ("\u{90e8}\u{7f72}", &["deploy"]),
    ("\u{63d0}\u{4ea4}", &["commit"]),
    ("\u{4ee3}\u{7801}", &["code"]),
    ("\u{5b89}\u{5168}", &["security"]),
    ("\u{6027}\u{80fd}", &["performance"]),
    ("\u{5199}\u{4f5c}", &["writing"]),
    ("\u{603b}\u{7ed3}", &["summary"]),
    ("\u{7ffb}\u{8bd1}", &["translate"]),
    ("\u{641c}\u{7d22}", &["search"]),
    ("\u{7814}\u{7a76}", &["research"]),
    ("\u{8ba1}\u{5212}", &["plan"]),
    ("\u{8bbe}\u{8ba1}", &["design"]),
    ("\u{67b6}\u{6784}", &["architecture"]),
    ("\u{6570}\u{636e}\u{5e93}", &["database"]),
    ("\u{63a5}\u{53e3}", &["api"]),
    ("\u{524d}\u{7aef}", &["frontend"]),
    ("\u{540e}\u{7aef}", &["backend"]),
    ("\u{63d2}\u{4ef6}", &["plugin"]),
    ("\u{81ea}\u{52a8}\u{5316}", &["automation"]),
    ("\u{6280}\u{80fd}", &["skill"]),
];

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "into", "when", "use", "user", "your",
    "you", "are", "not", "but", "can", "all", "any", "may", "must", "before", "after", "then",
    "than", "only", "its", "has", "have", "will", "should", "one", "out", "new", "them", "they",
    "their", "there", "what", "which", "who", "how", "why", "was", "were", "been", "being", "over",
    "under", "more", "most", "some", "such", "also", "very", "just", "about", "need", "needs",
    "using", "used", "make", "makes", "get", "gets", "does", "did", "done", "each",
];

/// Extract lowercase alphanumeric words (Unicode-aware: CJK runs stay intact as
/// one token, which is fine because CJK keywords are matched by substring).
fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

/// ASCII word-boundary phrase match. `needle` is matched case-insensitively;
/// a match only counts when the characters on both sides (if any) are NOT
/// ASCII alphanumerics. This lets "pdf" match a Chinese phrase with "pdf"
/// embedded inside it while "go" does not match "good".
fn contains_ascii_phrase(hay_lower: &str, needle: &str) -> bool {
    let needle = needle.trim().to_lowercase();
    if needle.is_empty() || !needle.is_ascii() {
        return false;
    }
    let mut from = 0usize;
    while let Some(pos) = hay_lower[from..].find(&needle) {
        let start = from + pos;
        let end = start + needle.len();
        let before_ok = hay_lower[..start]
            .chars()
            .next_back()
            .map(|c| !c.is_ascii_alphanumeric())
            .unwrap_or(true);
        let after_ok = hay_lower[end..]
            .chars()
            .next()
            .map(|c| !c.is_ascii_alphanumeric())
            .unwrap_or(true);
        if before_ok && after_ok {
            return true;
        }
        if let Some(ch) = hay_lower[start..].chars().next() {
            from = start + ch.len_utf8();
        } else {
            break;
        }
    }
    false
}

fn contains_cjk_term(hay_lower: &str, needle: &str) -> bool {
    let n = needle.trim().to_lowercase();
    if n.chars().count() < 2 {
        return false;
    }
    hay_lower.contains(&n)
}

/// Match one keyword (trigger/tag/name token) against the lowercased input.
fn keyword_matches(input_lower: &str, expanded: &HashSet<String>, kw: &str) -> bool {
    let k = kw.trim().to_lowercase();
    if k.is_empty() {
        return false;
    }
    if k.is_ascii() {
        if k.contains(' ') || k.contains('-') || k.contains('_') {
            let spaced = k.replace(['-', '_'], " ");
            if contains_ascii_phrase(input_lower, &k) || contains_ascii_phrase(input_lower, &spaced)
            {
                return true;
            }
            let parts: Vec<&str> = spaced.split_whitespace().collect();
            return !parts.is_empty()
                && parts
                    .iter()
                    .all(|p| expanded.contains(*p) || contains_ascii_phrase(input_lower, p));
        }
        expanded.contains(&k) || contains_ascii_phrase(input_lower, &k)
    } else {
        contains_cjk_term(input_lower, &k)
    }
}

fn expand_input(input_lower: &str) -> HashSet<String> {
    let mut set: HashSet<String> = words(input_lower).into_iter().collect();
    for (cn, ens) in BILINGUAL_ALIASES {
        if input_lower.contains(cn) {
            for e in *ens {
                set.insert((*e).to_string());
            }
        }
    }
    set
}

fn meaningful_words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in words(&text.to_lowercase()) {
        if w.len() < 3 && w.is_ascii() {
            continue;
        }
        if STOPWORDS.contains(&w.as_str()) {
            continue;
        }
        if !out.contains(&w) {
            out.push(w);
        }
    }
    out
}

/// Score one skill against one user input.
pub fn score_skill(input: &str, pack: &SkillPack) -> SkillMatch {
    let input_lower = input.to_lowercase();
    let expanded = expand_input(&input_lower);
    let mut score = 0.0f32;
    let mut reasons: Vec<&'static str> = Vec::new();

    // 1. Explicit name mention: $name, the full name, or the spaced phrase.
    let name_lower = pack.name.to_lowercase();
    let name_spaced = name_lower.replace(['-', '_', '.'], " ");
    let explicit = contains_ascii_phrase(&input_lower, &format!("${name_lower}"))
        || (name_lower.is_ascii()
            && (contains_ascii_phrase(&input_lower, &name_lower)
                || contains_ascii_phrase(&input_lower, &name_spaced)))
        || (!name_lower.is_ascii() && contains_cjk_term(&input_lower, &name_lower));
    if explicit {
        score += 4.0;
        reasons.push("name");
    }

    // 2. Name tokens: all tokens present = strong; a subset is weak evidence.
    let name_tokens: Vec<String> = words(&name_lower);
    let known_name_tokens: Vec<String> = name_tokens
        .iter()
        .filter(|t| !STOPWORDS.contains(&t.as_str()))
        .cloned()
        .collect();
    if !known_name_tokens.is_empty() {
        let hits = known_name_tokens
            .iter()
            .filter(|t| keyword_matches(&input_lower, &expanded, t))
            .count();
        if hits == known_name_tokens.len() {
            if !explicit && known_name_tokens.len() >= 2 {
                score += 3.0;
                reasons.push("name-tokens");
            } else if known_name_tokens.len() == 1 && !explicit {
                score += 1.0;
                reasons.push("name-token");
            }
        } else if hits > 0 && !explicit {
            let add = (hits as f32).min(2.0);
            score += add;
            reasons.push("name-token");
        }
    }

    // 3. Triggers: the strongest opt-in signal (3.0 each, capped at 4 hits).
    let mut trigger_hits = 0usize;
    for t in &pack.triggers {
        if keyword_matches(&input_lower, &expanded, t) {
            score += 3.0;
            trigger_hits += 1;
            if trigger_hits >= 4 {
                break;
            }
        }
    }
    if trigger_hits > 0 {
        reasons.push("trigger");
    }

    // 4. Tags: 1.5 each, capped at 2.
    let mut tag_hits = 0usize;
    for t in &pack.tags {
        if keyword_matches(&input_lower, &expanded, t) {
            score += 1.5;
            tag_hits += 1;
            if tag_hits >= 2 {
                break;
            }
        }
    }
    if tag_hits > 0 {
        reasons.push("tag");
    }

    // 5. Weak signals (description / when_to_use words): capped at 1.0 total,
    // so at the default threshold they can only tip a candidate over the line
    // together with a name/trigger/tag hit.
    let mut weak_hits = 0usize;
    let mut weak_words: Vec<String> = meaningful_words(&pack.description);
    weak_words.extend(meaningful_words(&pack.when_to_use));
    for w in &weak_words {
        if keyword_matches(&input_lower, &expanded, w) {
            weak_hits += 1;
        }
    }
    if weak_hits > 0 {
        score += (weak_hits as f32 * 0.25).min(1.0);
        reasons.push("description");
    }

    SkillMatch {
        name: pack.name.clone(),
        score,
        reasons,
    }
}

/// Rank all skills for one input. Only skills at or above the threshold are
/// returned, best score first (ties broken by name for determinism).
pub fn rank_skills(input: &str, idx: &SkillIndex, cfg: &SkillRouteConfig) -> Vec<SkillMatch> {
    let cfg = cfg.sanitized();
    if cfg.route_mode() == SkillRouteMode::Off || input.trim().is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<SkillMatch> = idx
        .packs()
        .iter()
        .map(|p| score_skill(input, p))
        .filter(|m| m.score >= cfg.threshold)
        .collect();
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    hits.truncate(cfg.max_matches);
    hits
}

fn one_line(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        flat.chars().take(max).collect::<String>()
    }
}

/// Build the turn plan for one user input against an already-loaded index
/// (pure: no filesystem access, easy to test against temp skill roots).
pub fn plan_turn_with_index(
    input: &str,
    idx: &SkillIndex,
    cfg: &SkillRouteConfig,
) -> SkillTurnPlan {
    let cfg = cfg.sanitized();
    let mode = cfg.route_mode();
    if mode == SkillRouteMode::Off || input.trim().is_empty() {
        return SkillTurnPlan::default();
    }
    let hits = rank_skills(input, idx, &cfg);
    if hits.is_empty() {
        return SkillTurnPlan::default();
    }
    let matched: Vec<String> = hits.iter().map(|h| h.name.clone()).collect();
    let mut context = String::from(
        "<system-reminder>Skill routing: this request matches installed skill(s): ",
    );
    for (i, h) in hits.iter().enumerate() {
        if i > 0 {
            context.push_str(", ");
        }
        if let Some(p) = idx.get(&h.name) {
            context.push_str(&format!("{}: {}", h.name, one_line(&p.description, 160)));
        } else {
            context.push_str(&h.name);
        }
    }
    context.push_str(
        ". Each one-line summary above is a catalog entry; use_skill(name) reads that pack's full instructions and supporting files.",
    );
    let mut auto_loaded = false;
    if mode == SkillRouteMode::Auto {
        if let Some(best) = hits.first() {
            if let Some(body) = idx.load_body(&best.name) {
                auto_loaded = true;
                let cap = cfg.auto_load_max_chars;
                let shown = if body.chars().count() > cap {
                    let mut cut: String = body.chars().take(cap).collect();
                    cut.push_str(
                        "\n\n[Close] skill body truncated for context budget; call use_skill to read the rest.",
                    );
                    cut
                } else {
                    body
                };
                context.push_str(&format!(
                    " The full instructions of the best matching skill ({}) are included below.</system-reminder>\n\n{}",
                    best.name, shown
                ));
            }
        }
    }
    if !auto_loaded {
        context.push_str("</system-reminder>");
    }
    SkillTurnPlan {
        matched,
        context: Some(context),
        auto_loaded,
    }
}

/// Load the workspace skill index and build the turn plan.
pub fn plan_turn(input: &str, workspace: &Path, cfg: &SkillRouteConfig) -> SkillTurnPlan {
    if cfg.sanitized().route_mode() == SkillRouteMode::Off || input.trim().is_empty() {
        return SkillTurnPlan::default();
    }
    let idx = SkillIndex::load(workspace);
    plan_turn_with_index(input, &idx, cfg)
}

/// One light reminder when the model starts acting without loading a matched
/// skill. Returns None when routing is off, the reminder switch is off, auto
/// mode already loaded the body, or nothing matched. The loop sends at most
/// one per turn.
pub fn missed_skill_reminder(
    matched: &[String],
    already_used: bool,
    auto_loaded: bool,
    cfg: &SkillRouteConfig,
) -> Option<String> {
    let cfg = cfg.sanitized();
    if !cfg.enabled || !cfg.remind_on_skip || already_used || auto_loaded || matched.is_empty() {
        return None;
    }
    let first = &matched[0];
    Some(format!(
        "<system-reminder>A skill pack matches this task ({}). If its instructions apply, use_skill(\"{}\") reads the full text and supporting files; if not, ignore it and continue.</system-reminder>",
        matched.join(", "),
        first
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skill_pack::SkillIndex;
    use std::path::PathBuf;

    fn tmpdir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "close_skill_route_{}_{}_{}",
            tag,
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn write_pack(root: &Path, dir: &str, raw: &str) {
        let d = root.join(dir);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("SKILL.md"), raw).unwrap();
    }

    fn legacy_review_pack(root: &Path) {
        write_pack(
            root,
            "code-review",
            "---\nname: code-review\ndescription: Review a diff or a file for concrete defects.\nwhen_to_use: the user asks for a review of code changes\n---\n\n# Review\nRead the diff first.\n",
        );
    }

    fn triggered_pack(root: &Path) {
        write_pack(
            root,
            "project-forge",
            "---\nname: project-forge\ndescription: Scaffold a new project from a template.\nwhen_to_use: the user wants to start a new project\ntriggers: [scaffold, new project, \u{65b0}\u{5efa}\u{9879}\u{76ee}, \u{811a}\u{624b}\u{67b6}]\ntags: project, template\n---\n\n# Forge\nCreate the folder layout first.\n",
        );
    }

    #[test]
    fn legacy_pack_without_new_fields_still_parses_and_matches() {
        let root = tmpdir("legacy");
        legacy_review_pack(&root);
        let idx = SkillIndex::from_roots(&[root.clone()]);
        let p = idx.get("code-review").unwrap();
        assert!(p.triggers.is_empty());
        assert!(p.tags.is_empty());
        let hits = rank_skills("please review this diff", &idx, &SkillRouteConfig::default());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "code-review");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn english_trigger_matches_with_word_boundaries_only() {
        let root = tmpdir("boundary");
        write_pack(
            &root,
            "go-helper",
            "---\nname: go-helper\ndescription: Help with the Go toolchain.\ntriggers: go, golang, build cache\n---\n\n# Go\nUse go build.\n",
        );
        let idx = SkillIndex::from_roots(&[root.clone()]);
        let cfg = SkillRouteConfig::default();
        assert!(rank_skills("good morning, how are you", &idx, &cfg).is_empty());
        assert!(rank_skills("compile with golang today", &idx, &cfg).len() == 1);
        assert!(rank_skills("please fix the build cache", &idx, &cfg).len() == 1);
        assert!(rank_skills("a good day", &idx, &cfg).is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn chinese_input_matches_chinese_triggers_and_bilingual_aliases() {
        let root = tmpdir("zh");
        triggered_pack(&root);
        legacy_review_pack(&root);
        let idx = SkillIndex::from_roots(&[root.clone()]);
        let cfg = SkillRouteConfig::default();

        let hits = rank_skills("\u{5e2e}\u{6211}\u{7528}\u{811a}\u{624b}\u{67b6}\u{65b0}\u{5efa}\u{9879}\u{76ee}", &idx, &cfg);
        assert_eq!(hits[0].name, "project-forge", "Chinese trigger must match");

        let hits = rank_skills("\u{5e2e}\u{6211}\u{5ba1}\u{67e5}\u{8fd9}\u{6bb5}\u{4ee3}\u{7801}\u{7684}\u{95ee}\u{9898}", &idx, &cfg);
        assert!(hits.iter().any(|h| h.name == "code-review"), "alias match: {hits:?}");

        let root2 = tmpdir("office");
        write_pack(
            &root2,
            "office",
            "---\nname: office\ndescription: Create and convert Word, Excel, PowerPoint and PDF files.\ntriggers: word, excel, pdf, document, spreadsheet, presentation\n---\n\n# Office\nUse the document tools.\n",
        );
        let idx2 = SkillIndex::from_roots(&[root2.clone()]);
        let hits = rank_skills("\u{628a}\u{8fd9}\u{4efd}\u{6587}\u{6863}\u{8f6c}\u{6210}PDF", &idx2, &cfg);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "office");
        let hits = rank_skills("\u{5e2e}\u{6211}\u{505a}\u{4e00}\u{4e2a}\u{8868}\u{683c}", &idx2, &cfg);
        assert_eq!(hits.len(), 1);
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&root2).ok();
    }

    #[test]
    fn unrelated_input_never_triggers_and_weak_words_alone_do_not_match() {
        let root = tmpdir("none");
        legacy_review_pack(&root);
        triggered_pack(&root);
        let idx = SkillIndex::from_roots(&[root.clone()]);
        let cfg = SkillRouteConfig::default();
        assert!(rank_skills("what is the weather in Paris tomorrow", &idx, &cfg).is_empty());
        assert!(rank_skills("", &idx, &cfg).is_empty());
        let hits = rank_skills("review", &idx, &cfg);
        assert!(hits.iter().all(|h| h.name != "project-forge"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn threshold_and_switch_are_configurable() {
        let root = tmpdir("cfg");
        legacy_review_pack(&root);
        let idx = SkillIndex::from_roots(&[root.clone()]);
        let mut cfg = SkillRouteConfig::default();
        cfg.threshold = 10.0;
        assert!(rank_skills("please review this diff", &idx, &cfg).is_empty());
        cfg.threshold = 1.5;
        cfg.enabled = false;
        assert!(rank_skills("please review this diff", &idx, &cfg).is_empty());
        assert!(plan_turn_with_index("please review this diff", &idx, &cfg).is_empty());
        cfg.enabled = true;
        cfg.mode = "off".to_string();
        assert!(plan_turn_with_index("please review this diff", &idx, &cfg).is_empty());
        cfg.mode = "hint".to_string();
        cfg.max_matches = 1;
        let plan = plan_turn_with_index("please review this diff", &idx, &cfg);
        assert_eq!(plan.matched.len(), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn hint_mode_injects_english_context_and_auto_mode_loads_body() {
        let root = tmpdir("mode");
        legacy_review_pack(&root);
        let idx = SkillIndex::from_roots(&[root.clone()]);
        let mut cfg = SkillRouteConfig::default();
        cfg.mode = "hint".to_string();
        let plan = plan_turn_with_index("please review this diff", &idx, &cfg);
        let ctx = plan.context.expect("hint context");
        assert!(ctx.contains("use_skill"));
        assert!(ctx.contains("code-review"));
        assert!(ctx.contains("full instructions"), "{ctx}");
        let lower = ctx.to_lowercase();
        assert!(!lower.contains("before planning or acting"), "hint must not order the model: {ctx}");
        assert!(!lower.contains("follow its procedure"), "hint must not order the model: {ctx}");
        assert!(!lower.contains("follow it as"), "hint must not order the model: {ctx}");
        assert!(!ctx.contains("Read the diff first"), "hint must not ship the body");
        assert!(!plan.auto_loaded);

        cfg.mode = "auto".to_string();
        let plan = plan_turn_with_index("please review this diff", &idx, &cfg);
        let ctx = plan.context.expect("auto context");
        assert!(plan.auto_loaded);
        assert!(ctx.contains("Read the diff first"), "auto mode must load the body");
        assert!(ctx.contains("use_skill"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn missed_skill_reminder_is_one_light_message_and_respects_switches() {
        let cfg = SkillRouteConfig::default();
        let names = vec!["code-review".to_string()];
        let msg = missed_skill_reminder(&names, false, false, &cfg).expect("reminder");
        assert!(msg.contains("use_skill"));
        assert!(msg.contains("code-review"));
        let lower = msg.to_lowercase();
        assert!(!lower.contains("without loading"), "note must not scold: {msg}");
        assert!(!lower.contains("before continuing"), "note must not order the model: {msg}");
        assert!(!lower.contains("follow its procedure"), "note must not order the model: {msg}");
        assert!(missed_skill_reminder(&names, true, false, &cfg).is_none());
        assert!(missed_skill_reminder(&names, false, true, &cfg).is_none());
        assert!(missed_skill_reminder(&[], false, false, &cfg).is_none());
        let mut off = cfg.clone();
        off.remind_on_skip = false;
        assert!(missed_skill_reminder(&names, false, false, &off).is_none());
    }

    #[test]
    fn model_visible_routing_text_is_english() {
        let root = tmpdir("en");
        triggered_pack(&root);
        let idx = SkillIndex::from_roots(&[root.clone()]);
        for mode in ["hint", "auto"] {
            let mut cfg = SkillRouteConfig::default();
            cfg.mode = mode.to_string();
            let plan = plan_turn_with_index("\u{5e2e}\u{6211}\u{7528}\u{811a}\u{624b}\u{67b6}\u{65b0}\u{5efa}\u{9879}\u{76ee}", &idx, &cfg);
            let ctx = plan.context.unwrap();
            assert!(
                !ctx.chars().any(|c| {
                    let u = c as u32;
                    (0x3400..=0x4DBF).contains(&u) || (0x4E00..=0x9FFF).contains(&u)
                }),
                "routing context must be English even for Chinese input: {ctx}"
            );
        }
        let msg = missed_skill_reminder(
            &["project-forge".into()],
            false,
            false,
            &SkillRouteConfig::default(),
        )
        .unwrap();
        assert!(!msg.chars().any(|c| (0x4E00..=0x9FFF).contains(&(c as u32))));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn config_parses_old_and_new_shapes() {
        let d: SkillRouteConfig = toml::from_str("").unwrap();
        assert_eq!(d, SkillRouteConfig::default());
        assert!(d.enabled);
        assert_eq!(d.route_mode(), SkillRouteMode::Hint);
        let c: SkillRouteConfig =
            toml::from_str("enabled = true\nmode = \"auto\"\nthreshold = 2.5\nmax_matches = 3\n").unwrap();
        assert_eq!(c.route_mode(), SkillRouteMode::Auto);
        assert_eq!(c.threshold, 2.5);
        assert_eq!(c.max_matches, 3);
        let bad = SkillRouteConfig { threshold: f32::NAN, max_matches: 0, ..Default::default() };
        let s = bad.sanitized();
        assert_eq!(s.threshold, DEFAULT_SKILL_THRESHOLD);
        assert_eq!(s.max_matches, 1);
    }
}
