//! Third-party skills — a directory of SKILL.md packs the agent can load.
//!
//! This is deliberately NOT the same thing as crate::skill (the self-evolved
//! tool cache). A skill pack is authored by a human or another agent as plain
//! markdown, dropped into a directory, and discovered at runtime:
//!
//!   ~/.close-code/skills/<name>/SKILL.md     (user-wide)
//!   <workspace>/.close/skills/<name>/SKILL.md (this project only)
//!
//! The prompt gets an INDEX (name + description + when_to_use, one line each),
//! never the bodies: a pack may be 40 KB, and an agent that has 30 of them must
//! not pay 1.2 MB of context for procedures it will not use. The model loads one
//! with the use_skill tool, which returns the body verbatim.
//!
//! Precedence: a project pack with the same name overrides the user pack. An
//! invalid pack (no frontmatter, empty description, bad name) is skipped with a
//! warning — one broken third-party skill must not take the whole index down.

use std::path::{Path, PathBuf};

/// One discovered skill pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillPack {
    pub name: String,
    pub description: String,
    pub when_to_use: String,
    /// v4.1.0: optional trigger keywords/phrases (English or Chinese) used by
    /// the automatic skill router (skill_route.rs). Missing in old packs, so
    /// an empty list is the backward-compatible default.
    pub triggers: Vec<String>,
    /// v4.1.0: optional topic tags used for routing; same compatibility rule.
    pub tags: Vec<String>,
    pub version: String,
    pub allowed_tools: Vec<String>,
    pub body: String,
    pub dir: PathBuf,
}

/// All packs visible from one workspace, deduped by name.
#[derive(Debug, Clone, Default)]
pub struct SkillIndex {
    packs: Vec<SkillPack>,
    /// Packs that failed to parse. Kept so close skill list can explain why a
    /// directory the user dropped in is not showing up.
    pub rejected: Vec<(PathBuf, String)>,
}

/// Bundled office skill (Document tool family instructions).
pub const BUNDLED_OFFICE_SKILL: &str = include_str!("../../skills/office/SKILL.md");

impl SkillIndex {
    /// Load the user root and the project root, project last (it wins).
    pub fn load(workspace: &Path) -> Self {
        let user = crate::paths::config_root().join("skills");
        let project = workspace.join(".close").join("skills");
        // v1.3.0: skills shipped inside an installed plugin manifest. They go
        // FIRST so a user file or a project pack with the same name overrides
        // a plugin — the narrowest scope wins, as everywhere else.
        let mut roots: Vec<std::path::PathBuf> = Vec::new();
        for m in crate::plugin_manifest::installed() {
            roots.extend(m.skill_roots());
        }
        roots.push(user);
        roots.push(project);
        let mut idx = Self::from_roots(&roots);
        // Bundled office skill: lowest precedence so user/project/plugin packs
        // with the same name override it.
        if idx.get("office").is_none() {
            if let Ok(pack) = parse_skill(BUNDLED_OFFICE_SKILL, std::path::Path::new("office")) {
                idx.insert(pack);
            }
        }
        idx
    }

    /// Load from explicit roots, in precedence order (later wins).
    pub fn from_roots(roots: &[PathBuf]) -> Self {
        let mut idx = SkillIndex::default();
        for root in roots {
            idx.scan(root);
        }
        idx
    }

    fn scan(&mut self, root: &Path) {
        let entries = match std::fs::read_dir(root) {
            Ok(e) => e,
            Err(_) => return,
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            let file = dir.join("SKILL.md");
            if !file.is_file() {
                continue;
            }
            let raw = match std::fs::read_to_string(&file) {
                Ok(s) => s,
                Err(e) => {
                    self.rejected.push((dir.clone(), format!("unreadable: {e}")));
                    continue;
                }
            };
            match parse_skill(&raw, &dir) {
                Ok(pack) => self.insert(pack),
                Err(e) => self.rejected.push((dir.clone(), e)),
            }
        }
    }

    fn insert(&mut self, pack: SkillPack) {
        if let Some(slot) = self.packs.iter_mut().find(|p| p.name == pack.name) {
            *slot = pack;
        } else {
            self.packs.push(pack);
        }
        self.packs.sort_by(|a, b| a.name.cmp(&b.name));
    }

    pub fn get(&self, name: &str) -> Option<&SkillPack> {
        let want = name.trim().trim_start_matches('$');
        self.packs.iter().find(|p| p.name.eq_ignore_ascii_case(want))
    }

    pub fn packs(&self) -> &[SkillPack] {
        &self.packs
    }

    pub fn len(&self) -> usize {
        self.packs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.packs.is_empty()
    }

    /// The block appended to the system prompt. EMPTY when there are no packs —
    /// an install with no third-party skills must produce a byte-identical
    /// prompt to the previous version.
    pub fn index_for_prompt(&self) -> String {
        if self.packs.is_empty() {
            return String::new();
        }
        let mut out = String::from(
            "\n\n==================== AVAILABLE SKILLS (use_skill) ====================\n\
             Skill packs are reference material. Each entry below lists a skill, the \
             situations it covers, and its trigger words. When a pack's full \
             instructions are needed, use_skill(name) reads them and lists its \
             supporting files.\n",
        );
        for p in &self.packs {
            out.push_str(&format!("- {}: {}", p.name, one_line(&p.description, 220)));
            if !p.when_to_use.trim().is_empty() {
                out.push_str(&format!(" (use when: {})", one_line(&p.when_to_use, 160)));
            }
            let trig = ascii_triggers(&p.triggers);
            if !trig.is_empty() {
                out.push_str(&format!(" (triggers: {})", trig.join(", ")));
            }
            out.push('\n');
        }
        out
    }

    /// The body a model gets from use_skill, including the sibling files that
    /// make a pack self-contained (references/, scripts/, templates/).
    pub fn load_body(&self, name: &str) -> Option<String> {
        let p = self.get(name)?;
        let mut out = format!(
            "# skill: {}\nversion: {}\ndir: {}\n",
            p.name,
            if p.version.is_empty() { "-" } else { &p.version },
            p.dir.display(),
        );
        if !p.when_to_use.trim().is_empty() {
            out.push_str(&format!("use when: {}\n", one_line(&p.when_to_use, 200)));
        }
        out.push('\n');
        out.push_str(p.body.trim());
        let extra = list_support_files(&p.dir);
        if !extra.is_empty() {
            out.push_str("\n\nSupporting files in this skill directory (read them with read_file):\n");
            for f in extra {
                out.push_str(&format!("- {}\n", f));
            }
        }
        if !p.allowed_tools.is_empty() {
            out.push_str(&format!(
                "\nDeclared tool allowlist: {}\n",
                p.allowed_tools.join(", ")
            ));
        }
        Some(out)
    }
}

fn one_line(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max).collect();
        format!("{cut}...")
    }
}

/// Files next to SKILL.md, relative to the pack dir, bounded (a pack with a
/// node_modules must not print 40 000 paths).
fn list_support_files(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    walk(dir, dir, 0, &mut out);
    out.sort();
    out.truncate(40);
    out
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > 2 || out.len() >= 40 {
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for e in entries.filter_map(|e| e.ok()) {
        let p = e.path();
        if p.file_name().map(|n| n == "SKILL.md").unwrap_or(false) {
            continue;
        }
        if p.is_dir() {
            walk(root, &p, depth + 1, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// Parse one SKILL.md.
///
/// v1.3.0: the frontmatter is read as a YAML SUBSET, so packs authored for
/// the reference implementation (or any other agent that writes YAML frontmatter) load unchanged:
///
///   name: code-review
///   description: Build for AWS: ECS        <- a value may contain colons
///   metadata:
///     short-description: One line        <- nested block
///   notes: |
///     block scalar                        <- literal block
///
/// The subset is deliberately small — mappings, scalars, quoted scalars and
/// literal/folded block scalars — and it is implemented here instead of pulling
/// in a YAML crate: a third-party pack must not be able to make the agent load
/// a parser (let alone a "billion laughs" one). The old flat
/// "key: value" format is a strict subset of this, so every pack that worked
/// before still works.
pub fn parse_skill(raw: &str, dir: &Path) -> Result<SkillPack, String> {
    let text = raw.trim_start_matches('\u{feff}');
    // v1.1.22 fix (review BLOCK): the body offset must be counted from the RAW
    // line bytes. str::lines() strips BOTH the \n and the \r, and the old code
    // added a fixed +1 per line, so every CRLF pack sliced the body a few
    // bytes early — corrupting it, and on a pack whose last frontmatter value
    // ended in a multi-byte character, slicing at a non-char-boundary and
    // PANICKING inside the prompt builder. split_inclusive keeps the exact
    // bytes, so the cumulative length is always a valid char boundary.
    let mut lines = text.split_inclusive('\n');
    let first_raw = lines.next().unwrap_or("");
    if first_raw.trim() != "---" {
        return Err("missing frontmatter (the file must start with ---)".to_string());
    }
    let mut front: Vec<FrontLine> = Vec::new();
    let mut body_start = None;
    let mut consumed = first_raw.len();
    for line_raw in lines.by_ref() {
        consumed += line_raw.len();
        let t = line_raw.trim();
        if t == "---" {
            body_start = Some(consumed.min(text.len()));
            break;
        }
        front.push(FrontLine {
            indent: line_raw.len() - line_raw.trim_start().len(),
            text: t.to_string(),
        });
    }
    let body_start = body_start.ok_or_else(|| "frontmatter is not closed with ---".to_string())?;
    let body = text[body_start..].trim().to_string();
    if body.is_empty() {
        return Err("SKILL.md has no body".to_string());
    }

    let meta = parse_frontmatter(&front)?;

    let get = |key: &str| meta.get(key).cloned().unwrap_or_default();
    let dir_name = dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut name = get("name");
    if name.trim().is_empty() {
        name = dir_name;
    }
    let name = name.trim().to_string();
    if !valid_name(&name) {
        return Err(format!(
            "invalid skill name {name:?} (1-64 characters, no path separators)"
        ));
    }
    let description = get("description");
    if description.trim().is_empty() {
        return Err("frontmatter needs a description".to_string());
    }
    // the reference implementation writes its one-liner under metadata.short-description; our own
    // format calls it when_to_use. Accept both, and let our own key win.
    let when_to_use = {
        let ours = get("when_to_use");
        if ours.trim().is_empty() {
            get("metadata.short-description")
        } else {
            ours
        }
    };
    let allowed_tools = get("allowed-tools")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    // v4.1.0: optional routing metadata. Old packs omit these keys and get
    // empty lists; the parser never fails because a routing field is absent.
    let triggers = {
        let raw = first_non_empty(&[
            get("triggers"),
            get("trigger"),
            get("metadata.triggers"),
            get("metadata.trigger"),
        ]);
        split_list(&raw)
    };
    let tags = {
        let raw = first_non_empty(&[get("tags"), get("metadata.tags")]);
        split_list(&raw)
    };
    Ok(SkillPack {
        name,
        description,
        when_to_use,
        triggers,
        tags,
        version: get("version"),
        allowed_tools,
        body,
        dir: dir.to_path_buf(),
    })
}

/// One frontmatter line: its indentation and its trimmed text.
struct FrontLine {
    indent: usize,
    text: String,
}

/// Parse the YAML subset into a flat map. Nested mappings are flattened with
/// a dot ("metadata.short-description"), which is exactly what the two
/// formats we care about need.
fn parse_frontmatter(
    lines: &[FrontLine],
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let mut out: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    let mut i = 0usize;
    // The stack of (indent, key) prefixes for nested mappings.
    let mut stack: Vec<(usize, String)> = Vec::new();
    // v4.1.0: a YAML-style sequence ("- item" lines) under the previous key.
    let mut list_key: Option<String> = None;
    while i < lines.len() {
        let line = &lines[i];
        i += 1;
        if line.text.is_empty() || line.text.starts_with('#') {
            continue;
        }
        if line.text.starts_with("- ") {
            let item = unquote(line.text.trim_start_matches("- ").trim());
            if let Some(key) = list_key.clone() {
                if !item.is_empty() {
                    let slot = out.entry(key).or_default();
                    if !slot.is_empty() {
                        slot.push_str(", ");
                    }
                    slot.push_str(&item);
                }
                continue;
            }
            return Err(format!("frontmatter line has no colon: {}", line.text));
        }
        list_key = None;
        let (k, v) = match line.text.split_once(':') {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim().to_string()),
            None => return Err(format!("frontmatter line has no colon: {}", line.text)),
        };
        if k.is_empty() {
            return Err(format!("frontmatter line has an empty key: {}", line.text));
        }
        while let Some((indent, _)) = stack.last() {
            if *indent >= line.indent {
                stack.pop();
            } else {
                break;
            }
        }
        let prefix: Vec<String> = stack.iter().map(|(_, k)| k.clone()).collect();
        // A block scalar: the value continues on the following, deeper lines.
        if v == "|" || v == ">" || v == "|-" || v == ">-" {
            let mut buf: Vec<String> = Vec::new();
            // The block's content is indented deeper than the KEY line.
            let base = line.indent;
            while let Some(next) = lines.get(i) {
                if next.text.is_empty() || next.indent <= base {
                    break;
                }
                buf.push(next.text.clone());
                i += 1;
            }
            let joined = if v.starts_with('|') {
                buf.join("\n")
            } else {
                buf.join(" ")
            };
            let key = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{}.{}", prefix.join("."), k)
            };
            out.insert(key, joined.trim().to_string());
            continue;
        }
        // A nested mapping: the key has no value and the next lines are deeper.
        if v.is_empty() {
            let key = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{}.{}", prefix.join("."), k)
            };
            // v4.1.0: "key:" followed by "- item" lines is a sequence, not a
            // nested mapping. Collect it into one comma-joined value so the
            // flat map keeps working for triggers/tags.
            let next_is_list = lines
                .get(i)
                .map(|l| l.text.starts_with("- ") && l.indent >= line.indent)
                .unwrap_or(false);
            if next_is_list {
                out.insert(key.clone(), String::new());
                list_key = Some(key);
                continue;
            }
            let deeper = lines.get(i).map(|l| l.indent > line.indent).unwrap_or(false);
            if deeper {
                stack.push((line.indent, k.clone()));
                continue;
            }
            // An empty scalar is a real (empty) value, not a nested block.
            out.insert(key, String::new());
            continue;
        }
        let value = unquote(&v);
        let key = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{}.{}", prefix.join("."), k)
        };
        out.insert(key, value);
    }
    Ok(out)
}

fn first_non_empty(values: &[String]) -> String {
    for v in values {
        if !v.trim().is_empty() {
            return v.clone();
        }
    }
    String::new()
}

/// Split a frontmatter list value (comma / semicolon / newline / inline YAML
/// brackets) into trimmed, deduplicated entries, bounded so a hostile pack
/// cannot flood the router.
pub fn split_list(raw: &str) -> Vec<String> {
    let mut s = raw.trim();
    if s.starts_with('[') && s.ends_with(']') {
        s = &s[1..s.len() - 1];
    }
    let mut out: Vec<String> = Vec::new();
    for part in s.split([',', ';', '\n', '|']) {
        let item = unquote(part.trim());
        let item = item.trim().trim_start_matches("- ").trim().to_string();
        if item.is_empty() || item.chars().count() > 80 {
            continue;
        }
        if !out.iter().any(|x: &String| x.eq_ignore_ascii_case(&item)) {
            out.push(item);
        }
        if out.len() >= 48 {
            break;
        }
    }
    out
}

/// Only ASCII triggers are shown in model-visible text so the model-facing
/// surface stays English even when a user pack carries Chinese triggers; the
/// router still uses every trigger for matching.
pub fn ascii_triggers(triggers: &[String]) -> Vec<String> {
    triggers
        .iter()
        .filter(|t| t.is_ascii() && !t.trim().is_empty())
        .take(8)
        .cloned()
        .collect()
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    if v.len() >= 2 {
        let b = v.as_bytes();
        if (b[0] == b'"' && b[v.len() - 1] == b'"') || (b[0] == b'\'' && b[v.len() - 1] == b'\'') {
            return v[1..v.len() - 1].to_string();
        }
    }
    v.to_string()
}

/// v1.3.0: the reference implementation only checks the LENGTH of a skill name, so a pack named
/// "AWS Ops" is legal there. We keep our own safety rule — a name is also a
/// lookup key, and a key that can escape the skills directory is a path
/// traversal — but drop the charset restriction so third-party packs load.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(|c| c.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_md(name: &str, desc: &str) -> String {
        format!(
            "---\nname: {name}\ndescription: {desc}\nwhen_to_use: when testing\nversion: 1\nallowed-tools: read_file, grep_files\n---\n\n# Body\nDo the thing.\n"
        )
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "close_skills_{}_{}_{}",
            tag,
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn parses_frontmatter_and_body() {
        let dir = tmpdir("parse");
        std::fs::create_dir_all(dir.join("review")).unwrap();
        let p = parse_skill(&pack_md("code-review", "Review a diff"), &dir.join("review")).unwrap();
        assert_eq!(p.name, "code-review");
        assert_eq!(p.description, "Review a diff");
        assert_eq!(p.when_to_use, "when testing");
        assert_eq!(p.allowed_tools, vec!["read_file", "grep_files"]);
        assert!(p.body.starts_with("# Body"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_missing_frontmatter_and_empty_body() {
        let dir = tmpdir("reject");
        assert!(parse_skill("# no frontmatter", &dir).is_err());
        assert!(parse_skill("---\nname: a\n---\n", &dir).is_err());
        assert!(parse_skill("---\nname: a\ndescription: d\n", &dir).is_err());
        // A missing name falls back to the directory name (documented).
        let ok = parse_skill("---\ndescription: d\n---\nbody", &dir.join("fallback")).unwrap();
        assert_eq!(ok.name, "fallback");
        // v1.3.0: a directory name with a space is a legal pack name (the reference implementation
        // only checks the length); it is still not a PATH.
        let spaced = parse_skill("---\ndescription: d\n---\nbody", &dir.join("Bad Name")).unwrap();
        assert_eq!(spaced.name, "Bad Name");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn crlf_frontmatter_never_corrupts_the_body_or_panics() {
        // Review BLOCK reproduction: seven CRLF frontmatter lines whose last
        // value ends in a multi-byte character made the old +1-per-line offset
        // land on a UTF-8 continuation byte, so text[off..] PANICKED inside the
        // prompt builder (and in `close skill validate`).
        let dir = tmpdir("crlf");
        let raw = "---\r\nname: crlf-pack\r\ndescription: d\r\nwhen_to_use: w\r\nversion: 1\r\nallowed-tools: read_file\r\nlicense: MIT\r\n---\r\n\r\n# Body\r\n\u{4e2d}\u{6587}\u{5c3e}\r\n";
        let p = parse_skill(raw, &dir.join("crlf")).expect("CRLF pack must parse");
        assert_eq!(p.name, "crlf-pack");
        assert!(p.body.starts_with("# Body"), "body was {:?}", p.body);
        assert!(p.body.contains("\u{4e2d}\u{6587}\u{5c3e}"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_path_like_names() {
        let dir = tmpdir("badname");
        // A path separator in the NAME is still refused: the name is a lookup
        // key, and a key that can escape the skills directory is a traversal.
        let bad = "---\nname: ../../etc\ndescription: d\n---\nbody";
        assert!(parse_skill(bad, &dir).is_err());
        let win = "---\nname: ..\\..\\etc\ndescription: d\n---\nbody";
        assert!(parse_skill(win, &dir).is_err());
        // v1.3.0: a mixed-case or spaced name is legal (the reference implementation only checks the
        // length); it was rejected before, which blocked third-party packs.
        let upper = "---\nname: CodeReview\ndescription: d\n---\nbody";
        assert_eq!(parse_skill(upper, &dir).unwrap().name, "CodeReview");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reference_style_yaml_frontmatter_loads() {
        // The exact shape the reference implementation writes (skills/src/parser.rs:46): YAML with a
        // nested metadata block, a colon inside a value and a quoted scalar.
        let dir = tmpdir("yaml");
        let raw = "---\nname: aws-ops\ndescription: \"Build for AWS: ECS\"\nmetadata:\n  short-description: Ship to AWS\n---\n\n# Body\nDo it.\n";
        let p = parse_skill(raw, &dir.join("aws-ops")).expect("YAML pack must parse");
        assert_eq!(p.name, "aws-ops");
        assert_eq!(p.description, "Build for AWS: ECS");
        assert_eq!(p.when_to_use, "Ship to AWS", "metadata.short-description must map to when_to_use");
        assert!(p.body.starts_with("# Body"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn block_scalars_are_read_and_flat_packs_still_work() {
        let dir = tmpdir("block");
        let raw = "---\nname: blocky\ndescription: d\nnotes: |\n  line one\n  line two\n---\n\nbody\n";
        let p = parse_skill(raw, &dir.join("blocky")).unwrap();
        assert_eq!(p.name, "blocky");
        // the old flat format is a subset and must keep working
        let flat = parse_skill(&pack_md("flat", "desc"), &dir.join("flat")).unwrap();
        assert_eq!(flat.description, "desc");
        assert_eq!(flat.when_to_use, "when testing");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn project_pack_overrides_user_pack_and_index_is_empty_without_packs() {
        let root = tmpdir("prec");
        let user = root.join("user");
        let project = root.join("project");
        for (base, desc) in [(&user, "from user"), (&project, "from project")] {
            let d = base.join("same");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("SKILL.md"), pack_md("same", desc)).unwrap();
        }
        let idx = SkillIndex::from_roots(&[user, project]);
        assert_eq!(idx.len(), 1);
        assert_eq!(idx.get("same").unwrap().description, "from project");
        std::fs::remove_dir_all(&root).ok();

        let empty = SkillIndex::default();
        assert_eq!(empty.index_for_prompt(), "", "no packs must add zero bytes");
    }

    #[test]
    fn index_lists_names_and_load_body_includes_support_files() {
        let root = tmpdir("index");
        let d = root.join("review");
        std::fs::create_dir_all(d.join("references")).unwrap();
        std::fs::write(d.join("SKILL.md"), pack_md("code-review", "Review a diff")).unwrap();
        std::fs::write(d.join("references").join("checklist.md"), "x").unwrap();
        let idx = SkillIndex::from_roots(&[root.clone()]);
        let text = idx.index_for_prompt();
        assert!(text.contains("code-review"));
        assert!(text.contains("use_skill"));
        assert!(!text.contains("# Body"), "the index must not ship the body");
        let body = idx.load_body("CODE-REVIEW").unwrap();
        assert!(body.contains("# Body"));
        assert!(body.contains("references/checklist.md"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn triggers_and_tags_are_optional_and_support_all_list_shapes() {
        let dir = tmpdir("trig");
        let legacy = parse_skill(
            "---\nname: legacy\ndescription: old pack\n---\n\n# Body\nDo it.\n",
            &dir.join("legacy"),
        )
        .unwrap();
        assert!(legacy.triggers.is_empty(), "legacy pack has no triggers");
        assert!(legacy.tags.is_empty(), "legacy pack has no tags");

        let inline = parse_skill(
            "---\nname: a\ndescription: d\ntriggers: review, code review, \u{5ba1}\u{67e5}\ntags: code, audit\n---\n\nbody\n",
            &dir.join("a"),
        )
        .unwrap();
        assert_eq!(inline.triggers, vec!["review", "code review", "\u{5ba1}\u{67e5}"]);
        assert_eq!(inline.tags, vec!["code", "audit"]);

        let bracket = parse_skill(
            "---\nname: b\ndescription: d\ntriggers: [word, pdf]\n---\n\nbody\n",
            &dir.join("b"),
        )
        .unwrap();
        assert_eq!(bracket.triggers, vec!["word", "pdf"]);

        let yaml_list = parse_skill(
            "---\nname: c\ndescription: d\ntriggers:\n  - scaffold\n  - \u{65b0}\u{5efa}\u{9879}\u{76ee}\ntags:\n  - project\n---\n\nbody\n",
            &dir.join("c"),
        )
        .unwrap();
        assert_eq!(yaml_list.triggers, vec!["scaffold", "\u{65b0}\u{5efa}\u{9879}\u{76ee}"]);
        assert_eq!(yaml_list.tags, vec!["project"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn prompt_index_is_a_neutral_catalog_with_ascii_triggers_only() {
        let root = tmpdir("idxinstr");
        let d = root.join("review");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("SKILL.md"),
            "---\nname: review\ndescription: Review a diff.\nwhen_to_use: before shipping\ntriggers: review, diff, \u{5ba1}\u{67e5}\n---\n\nbody\n",
        )
        .unwrap();
        let idx = SkillIndex::from_roots(&[root.clone()]);
        let text = idx.index_for_prompt();
        assert!(text.contains("AVAILABLE SKILLS"));
        assert!(text.contains("use_skill(name)"));
        assert!(text.contains("triggers: review, diff"), "{text}");
        // The catalog describes the resource; it does not order the model around.
        // B-07 (5.3.0): "BEFORE planning or acting" / "your FIRST action" are gone.
        let lower = text.to_lowercase();
        assert!(!lower.contains("before planning or acting"), "{text}");
        assert!(!lower.contains("first action"), "{text}");
        assert!(!lower.contains("never guess"), "{text}");
        assert!(!text.contains('\u{2026}'), "catalog must not use a Unicode ellipsis: {text}");
        assert!(text.is_ascii(), "catalog entries must be pure ASCII: {text}");
        assert!(
            !text.chars().any(|c| (0x4E00..=0x9FFF).contains(&(c as u32))),
            "model-visible index must stay English even when the pack has Chinese triggers: {text}"
        );
        // full body keeps when_to_use + body; Chinese triggers stay for matching only
        let body = idx.load_body("review").unwrap();
        assert!(body.contains("use when: before shipping"));
        assert!(body.contains("body"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_broken_pack_is_skipped_not_fatal() {
        let root = tmpdir("broken");
        let bad = root.join("bad");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("SKILL.md"), "no frontmatter").unwrap();
        let good = root.join("good");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join("SKILL.md"), pack_md("good", "works")).unwrap();
        let idx = SkillIndex::from_roots(&[root.clone()]);
        assert_eq!(idx.len(), 1);
        assert_eq!(idx.rejected.len(), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn one_line_truncates_with_ascii_ellipsis() {
        let long = "word ".repeat(80);
        let cut = one_line(&long, 220);
        assert!(cut.ends_with("..."), "{cut}");
        assert!(!cut.contains('\u{2026}'), "truncation marker must be ASCII: {cut}");
        assert!(cut.is_ascii(), "{cut}");
        assert_eq!(one_line("short text", 220), "short text");
    }
}
