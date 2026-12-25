//! `apply_patch` — v1.1 (P0-2, slice B1): the FREEFORM editing entry point.
//!
//! Why it exists: `write_file` / `smart_apply` / `multi_edit` are JSON tools
//! whose parameters (a path plus old/new strings, or an array of edit objects)
//! are easy to malform and whose reply is a status line. This tool takes ONE
//! blob of raw text — a patch — so the model writes the change the way it
//! already thinks about it, the arguments cannot drift into a nested JSON shape,
//! and the reply is a real unified diff. It mirrors OpenAI the reference TUI's
//! `apply_patch` syntax:
//!
//! ```text
//! *** Begin Patch
//! *** Update File: path/to/file
//! @@ optional locator context
//!  unchanged line
//! -removed line
//! +added line
//! *** Add File: path/to/new
//! +content
//! *** Delete File: path/to/gone
//! *** End Patch
//! ```
//!
//! Contract:
//! * Paths are RELATIVE to the session workspace. Absolute paths, `..`, and
//!   paths that denote a directory are refused while PARSING, before any file is
//!   read — a rejected patch can therefore never have written anything.
//! * One patch may touch many files and many hunks. Hunks apply in order and
//!   each one starts searching where the previous one ended, so two identical
//!   blocks in one file are addressed deterministically; `@@ <text>` moves the
//!   cursor to the first line containing that text first.
//! * Context matching escalates through three passes: exact, then
//!   trailing-whitespace-insensitive, then indentation-insensitive. A matched
//!   CONTEXT line keeps the file's own bytes (drifted indentation is not
//!   rewritten); only `+`/`-` lines change the file. CRLF vs LF never matters:
//!   files are parsed as LF and written back with the ending they arrived with,
//!   and a UTF-8 BOM is preserved.
//! * ALL-OR-NOTHING. Every section is parsed, every context located, every new
//!   content computed and syntax-checked IN MEMORY first; only then is anything
//!   written, and a write failure rolls the already-written files back. A bad
//!   hunk in the last section cannot leave the first file half-applied.
//! * `*** Delete File:` moves the file to the trash (undoable), like
//!   `delete_file` — never a hard delete.
//! * `*** Move to: <path>` (v3.0.6, capability coverage) renames the section's file.
//!   It is a directive of an `*** Update File:` section, so it may carry hunks
//!   (rename + edit in ONE call) or stand alone (pure rename). The target must
//!   NOT exist: move never overwrites, and a refused move writes nothing. The
//!   source goes through the same commit path as everything else — new bytes
//!   written to the target, source moved to the trash, all-or-nothing, one
//!   pre-image, one undo. Unlike delete + add, git records it as a rename.
//! * Every target is pre-imaged with `journal::pre_image` before the first byte
//!   is written, so the change is undoable even though
//!   `agent.rs::is_side_effecting` does not list this tool yet (that file is out
//!   of this slice's scope).
//!
//! What it does NOT do (next slices): GUI diff rendering, binary files, and
//! non-UTF-8 encodings (refused with a readable error).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

// ---------------------------------------------------------------------------
// Patch model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineKind {
    Context,
    Remove,
    Add,
}

#[derive(Debug, Clone, PartialEq)]
struct Hunk {
    /// Text after `@`, if the patch carried one.
    locator: Option<String>,
    lines: Vec<(LineKind, String)>,
}

#[derive(Debug, Clone, PartialEq)]
enum Section {
    /// `move_to` is the `*** Move to:` target, if the section carried one.
    Update { raw_path: String, move_to: Option<String>, hunks: Vec<Hunk> },
    Add { raw_path: String, lines: Vec<String> },
    Delete { raw_path: String },
}

impl Section {
    fn raw_path(&self) -> &str {
        match self {
            Section::Update { raw_path, .. } => raw_path,
            Section::Add { raw_path, .. } => raw_path,
            Section::Delete { raw_path, .. } => raw_path,
        }
    }

    /// The `*** Move to:` target, when the section renames its file.
    fn move_target(&self) -> Option<&str> {
        match self {
            Section::Update { move_to, .. } => move_to.as_deref(),
            _ => None,
        }
    }
}

fn strip_cr(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

fn ellipsis(text: &str, max: usize) -> String {
    let cleaned = text.trim_end();
    if cleaned.chars().count() <= max {
        return cleaned.to_string();
    }
    let mut out: String = cleaned.chars().take(max).collect();
    out.push('…');
    out
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

/// Parse the raw patch text into sections. Pure: no filesystem access, so the
/// path rules are enforced before a single byte is read.
fn parse_patch(text: &str) -> Result<Vec<Section>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let raw: Vec<&str> = text.split('\n').map(strip_cr).collect();

    let mut i = 0;
    while i < raw.len() && raw[i].trim().is_empty() {
        i += 1;
    }
    if i >= raw.len() {
        bail!("apply_patch: the patch text is empty. Pass the raw patch text, starting with `*** Begin Patch`.");
    }
    if raw[i].trim() != "*** Begin Patch" {
        bail!(
            "apply_patch: a patch must start with `*** Begin Patch`, but line {} is `{}`. \
             Send the FREEFORM patch text itself (not JSON, not a bare git diff, not wrapped in code fences).",
            i + 1,
            ellipsis(raw[i], 100)
        );
    }
    i += 1;

    let mut sections: Vec<Section> = Vec::new();
    let mut saw_end = false;
    while i < raw.len() {
        let line = raw[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if trimmed == "*** End Patch" {
            saw_end = true;
            i += 1;
            break;
        }
        if trimmed == "*** Begin Patch" {
            bail!("apply_patch: line {}: nested `*** Begin Patch` (one patch per call).", i + 1);
        }
        if let Some(rest) = trimmed.strip_prefix("*** Update File:") {
            let raw_path = rest.trim().to_string();
            require_header_path(&raw_path, i + 1, "Update")?;
            let section_no = sections.len() + 1;
            let (move_to, hunks, next) =
                parse_update_body(&raw, i + 1, &raw_path, section_no)?;
            if hunks.is_empty() && move_to.is_none() {
                bail!(
                    "apply_patch: line {}: `*** Update File: {}` has no hunk. \
                     Add `@@` and the context lines, add `*** Move to: <path>` to \
                     rename the file, or use `*** Add File:` / `*** Delete File:`.",
                    i + 1,
                    raw_path
                );
            }
            sections.push(Section::Update { raw_path, move_to, hunks });
            i = next;
        } else if let Some(rest) = trimmed.strip_prefix("*** Add File:") {
            let raw_path = rest.trim().to_string();
            require_header_path(&raw_path, i + 1, "Add")?;
            let (lines, next) = parse_add_body(&raw, i + 1, &raw_path)?;
            sections.push(Section::Add { raw_path, lines });
            i = next;
        } else if let Some(rest) = trimmed.strip_prefix("*** Delete File:") {
            let raw_path = rest.trim().to_string();
            require_header_path(&raw_path, i + 1, "Delete")?;
            sections.push(Section::Delete { raw_path });
            i += 1;
        } else if trimmed.starts_with("*** ") {
            bail!(
                "apply_patch: line {}: unknown directive `{}`. Supported: `*** Update File:`, \
                 `*** Add File:`, `*** Delete File:`, `*** Move to:` (inside an update \
                 section), `*** End Patch`.",
                i + 1,
                ellipsis(trimmed, 60)
            );
        } else {
            bail!(
                "apply_patch: line {}: expected a `*** ...` section header, but found `{}`. \
                 Every line outside `*** Add File:` must belong to a hunk under `*** Update File:`.",
                i + 1,
                ellipsis(line, 100)
            );
        }
    }

    if !saw_end {
        bail!("apply_patch: the patch is incomplete — it never reaches `*** End Patch`.");
    }
    for (j, line) in raw.iter().enumerate().skip(i) {
        if !line.trim().is_empty() {
            bail!(
                "apply_patch: line {}: text after `*** End Patch` (`{}`). Send exactly one patch per call.",
                j + 1,
                ellipsis(line, 80)
            );
        }
    }
    if sections.is_empty() {
        bail!("apply_patch: the patch has no file sections between `*** Begin Patch` and `*** End Patch`.");
    }

    // One section per file: two updates to the same path would have to be
    // re-matched against content this call itself changed, which is exactly the
    // ambiguous case the atomicity contract refuses.
    // v3.0.6 tool audit (T-P0-1): compare the NORMALISED path, not the raw
    // string, and name both spellings in the refusal so the model can see why
    // two sections it wrote became one file.
    let mut seen: Vec<(String, String)> = Vec::new();
    for sec in &sections {
        let key = section_key(sec.raw_path());
        if let Some((_, first)) = seen.iter().find(|(k, _)| *k == key) {
            bail!(
                "apply_patch: `{}` and `{}` name the same file — patch paths are normalised \
                 (`.` components are dropped, `\\` and `/` are one separator), so these are one \
                 file, not two. Merge their hunks into a single section: a file may only be \
                 touched once per patch, otherwise the second write would overwrite the first \
                 section's result. Nothing was written.",
                first,
                sec.raw_path()
            );
        }
        seen.push((key, sec.raw_path().to_string()));
    }

    // A `*** Move to:` target is a path this patch CREATES. Two sections that
    // both write it (a move plus an add, or two moves) would race inside one
    // plan, so refuse the patch while nothing has been read or written.
    let mut moves: Vec<(String, String)> = Vec::new();
    for sec in &sections {
        let Some(dest) = sec.move_target() else { continue };
        let dest_key = section_key(dest);
        // Moving a file onto its own path is reported by the plan with a
        // clearer message; only another section's path is a real collision.
        let own_key = section_key(sec.raw_path());
        if dest_key != own_key && seen.iter().any(|(k, _)| *k == dest_key) {
            bail!(
                "apply_patch: `*** Move to: {dest}` renames `{}` onto a path this patch also \
                 writes. Give the moved file a path no other section touches.",
                sec.raw_path()
            );
        }
        if let Some((other, _)) = moves.iter().find(|(_, d)| d == &dest_key) {
            bail!(
                "apply_patch: `*** Move to: {dest}` is the target of two moves \
                 (`{other}` and `{}`). One destination per patch.",
                sec.raw_path()
            );
        }
        moves.push((sec.raw_path().to_string(), dest_key));
    }

    Ok(sections)
}

fn require_header_path(raw_path: &str, line_no: usize, kind: &str) -> Result<()> {
    if raw_path.is_empty() {
        bail!("apply_patch: line {line_no}: `*** {kind} File:` needs a path after the colon.");
    }
    Ok(())
}

fn is_section_boundary(line: &str) -> bool {
    // T-P2-47: a hunk line ALWAYS starts with a marker character, so a context
    // line that happens to read ` *** something` is text, not a directive. The
    // old `trim_start()` made it one: a context line `*** Move to: other.txt`
    // (with its leading space) renamed the file instead of being matched.
    line.starts_with("***")
}

/// The identity of a patch path, computed WITHOUT touching the filesystem.
///
/// v3.0.6 tool audit (T-P0-1): "one section per file" used to compare the RAW
/// strings. `./a.txt` and `a.txt` are the same file but two different strings,
/// so both sections passed the check. Each section was then planned against the
/// SAME original bytes (planning happens before any write), so the second write
/// silently overwrote the first section's hunks and the reply still said
/// "Success. 2 file(s) changed". The same hole let two `*** Move to:` sections
/// rename one source twice: the first move took the file to the trash, the
/// second re-wrote a copy of the pre-image and trashed the source again, so both
/// destinations existed, the source was gone and nothing was reported as wrong.
///
/// The key drops `.` components, empty components and the separator choice.
/// `..` is kept as a component on purpose: `clean_rel_path` rejects it later
/// with its own message, and resolving it here would let `a/../b` impersonate
/// `b` in a path the parser has not yet refused.
fn section_key(raw: &str) -> String {
    let unified = raw.trim().replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for comp in unified.split('/') {
        match comp {
            "" | "." => {}
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Parse the body of an `*** Update File:` section. Returns the optional
/// `*** Move to:` target, the hunks, and the index of the first line that is NOT
/// part of this section.
///
/// `*** Move to:` is a directive of the section, not of a hunk: it may appear
/// before the first `@@`, between hunks, or alone (a pure rename). It is one per
/// section, and it never consumes hunk lines.
fn parse_update_body(
    raw: &[&str],
    mut i: usize,
    raw_path: &str,
    section_no: usize,
) -> Result<(Option<String>, Vec<Hunk>, usize)> {
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut current: Option<Hunk> = None;
    let mut move_to: Option<String> = None;

    while i < raw.len() {
        let line = raw[i];
        // Checked BEFORE the boundary test: a `*** Move to:` line belongs to this
        // section, every other `***` line ends it.
        if let Some(rest) = line.strip_prefix("*** Move to:") {
            let dest = rest.trim().to_string();
            if dest.is_empty() {
                bail!(
                    "apply_patch: section {section_no} (`{raw_path}`): line {} is `*** Move to:` \
                     with no target path. Write `*** Move to: new/path.ext`.",
                    i + 1
                );
            }
            if move_to.is_some() {
                bail!(
                    "apply_patch: section {section_no} (`{raw_path}`): a second `*** Move to:`. \
                     A file moves once per patch; merge the two targets into one."
                );
            }
            if let Some(done) = current.take() {
                if done.lines.is_empty() {
                    bail!(
                        "apply_patch: section {section_no} (`{raw_path}`): an `@@` hunk has no \
                         lines under it — give each `@@` at least one context line."
                    );
                }
                hunks.push(done);
            }
            move_to = Some(dest);
            i += 1;
            continue;
        }
        if is_section_boundary(line) {
            break;
        }
        if line.starts_with("@@") {
            if let Some(done) = current.take() {
                if done.lines.is_empty() {
                    bail!(
                        "apply_patch: section {section_no} (`{raw_path}`): an `@@` hunk has no lines \
                         under it — give each `@@` at least one context line."
                    );
                }
                hunks.push(done);
            }
            let locator = line[2..].trim().to_string();
            current = Some(Hunk {
                locator: if locator.is_empty() { None } else { Some(locator) },
                lines: Vec::new(),
            });
            i += 1;
            continue;
        }

        if line.is_empty() {
            // A blank line is either an intentional empty context line or the
            // separator before the next section. It is a separator only when
            // nothing but blank lines remain before a `***` header — otherwise
            // models that emit empty context lines lose the end of their hunk.
            let mut j = i + 1;
            while j < raw.len() && raw[j].trim().is_empty() {
                j += 1;
            }
            let next_is_header = j >= raw.len() || is_section_boundary(raw[j]);
            let hunk_started = current
                .as_ref()
                .map(|h| !h.lines.is_empty())
                .unwrap_or(false);
            if next_is_header {
                if let Some(done) = current.take() {
                    if !done.lines.is_empty() {
                        hunks.push(done);
                    }
                }
                return Ok((move_to, hunks, i));
            }
            if !hunk_started {
                // A blank line right after the `*** Update File:` header is
                // cosmetic; skip it instead of turning it into context.
                i += 1;
                continue;
            }
        }

        let (kind, text) = match line.as_bytes().first() {
            Some(b' ') => (LineKind::Context, &line[1..]),
            Some(b'+') => (LineKind::Add, &line[1..]),
            Some(b'-') => (LineKind::Remove, &line[1..]),
            None => (LineKind::Context, ""),
            _ => bail!(
                "apply_patch: section {section_no} (`{raw_path}`): line {} must start with ` ` \
                 (context), `+` (added) or `-` (removed), but is `{}`. A patch is not a git diff: \
                 keep the leading space on unchanged lines.",
                i + 1,
                ellipsis(line, 100)
            ),
        };

        match current.as_mut() {
            Some(hunk) => hunk.lines.push((kind, text.to_string())),
            None => {
                // A hunk without `@@` is legal: it is the first, unanchored hunk.
                let mut hunk = Hunk { locator: None, lines: Vec::new() };
                hunk.lines.push((kind, text.to_string()));
                current = Some(hunk);
            }
        }
        i += 1;
    }

    if let Some(done) = current.take() {
        if done.lines.is_empty() {
            bail!(
                "apply_patch: section {section_no} (`{raw_path}`): the last `@@` hunk has no lines."
            );
        }
        hunks.push(done);
    }
    Ok((move_to, hunks, i))
}

fn parse_add_body(raw: &[&str], mut i: usize, raw_path: &str) -> Result<(Vec<String>, usize)> {
    let mut lines: Vec<String> = Vec::new();
    while i < raw.len() {
        let line = raw[i];
        if is_section_boundary(line) {
            break;
        }
        if line.is_empty() {
            let mut j = i + 1;
            while j < raw.len() && raw[j].trim().is_empty() {
                j += 1;
            }
            let next_is_header = j >= raw.len() || is_section_boundary(raw[j]);
            if next_is_header {
                i = j;
                continue;
            }
            if lines.is_empty() {
                // Leading blank line(s) after the header: cosmetic.
                i = j;
                continue;
            }
            bail!(
                "apply_patch: `*** Add File: {raw_path}`: line {} is blank. Every content line of \
                 an added file starts with `+`; write an intentionally empty line as a lone `+`.",
                i + 1
            );
        }
        match line.strip_prefix('+') {
            Some(rest) => lines.push(rest.to_string()),
            None => bail!(
                "apply_patch: `*** Add File: {raw_path}`: line {} is `{}` — every content line of \
                 an added file must start with `+`.",
                i + 1,
                ellipsis(line, 100)
            ),
        }
        i += 1;
    }
    Ok((lines, i))
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

/// Validate a patch path and return it as a relative path under the workspace.
///
/// Refused here, before any I/O: empty, NUL, absolute (`/x`, `C:\x`, `\\host`),
/// any `..` component, a trailing `/`, and a path that normalises away entirely.
fn clean_rel_path(raw: &str, line_hint: &str) -> Result<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        bail!("[Patch Rejected] {line_hint}: the file path is empty.");
    }
    if raw.contains('\0') {
        bail!("[Patch Rejected] {line_hint}: the file path contains a NUL byte.");
    }
    let unified = raw.replace('\\', "/");
    if unified.starts_with('/') {
        bail!(
            "[Patch Rejected] {line_hint}: absolute path `{raw}`. Patch paths are relative to the \
             workspace root (e.g. `src/main.rs`)."
        );
    }
    if unified.starts_with("//") {
        bail!("[Patch Rejected] {line_hint}: UNC path `{raw}` is not allowed.");
    }
    let bytes = unified.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        bail!(
            "[Patch Rejected] {line_hint}: absolute (drive-letter) path `{raw}`. Patch paths are \
             relative to the workspace root."
        );
    }
    if unified.ends_with('/') {
        bail!("[Patch Rejected] {line_hint}: `{raw}` denotes a directory; apply_patch only edits files.");
    }

    let mut out = PathBuf::new();
    for comp in unified.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp == ".." {
            bail!(
                "[Patch Rejected] {line_hint}: `..` in `{raw}`. Path traversal is not allowed; \
                 patch paths must stay inside the workspace."
            );
        }
        out.push(comp);
    }
    if out.as_os_str().is_empty() {
        bail!("[Patch Rejected] {line_hint}: `{raw}` does not name a file inside the workspace.");
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tolerance {
    Exact,
    TrimEnd,
    Trim,
}

fn lines_equal(a: &str, b: &str, tol: Tolerance) -> bool {
    match tol {
        Tolerance::Exact => a == b,
        Tolerance::TrimEnd => a.trim_end() == b.trim_end(),
        Tolerance::Trim => a.trim() == b.trim(),
    }
}

/// Find `needle` in `hay` at or after `from`, under one tolerance pass.
fn find_block(hay: &[String], needle: &[&str], from: usize, tol: Tolerance) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    let last = hay.len() - needle.len();
    let start = from.min(hay.len());
    if start > last {
        return None;
    }
    (start..=last).find(|&i| {
        needle
            .iter()
            .enumerate()
            .all(|(k, want)| lines_equal(hay[i + k].as_str(), want, tol))
    })
}

/// Locate an `@@ <text>` anchor: an exact trimmed match first, then a substring.
fn find_locator(hay: &[String], locator: &str, from: usize) -> Option<usize> {
    let want = locator.trim();
    if want.is_empty() {
        return None;
    }
    let start = from.min(hay.len());
    (start..hay.len())
        .find(|&i| hay[i].trim() == want)
        .or_else(|| (start..hay.len()).find(|&i| hay[i].contains(want)))
}

fn char_bigrams(text: &str) -> Vec<(char, char)> {
    let chars: Vec<char> = text.chars().collect();
    chars.windows(2).map(|w| (w[0], w[1])).collect()
}

/// Cheap similarity used only for the "closest line" hint in an error message.
///
/// Character bigrams are what make a mistyped IDENTIFIER (`unique_typo` vs
/// `line3 unique_one`) score above zero: a mistyped identifier shares no prefix
/// and no whole token with the real line, so prefix/token scoring alone reports
/// "no similar line" exactly when the hint matters most.
fn similarity(target: &str, cand: &str, want: &HashSet<(char, char)>) -> usize {
    if cand.is_empty() {
        return 0;
    }
    if cand == target {
        return 1_000;
    }
    let prefix = cand.chars().zip(target.chars()).take_while(|(x, y)| x == y).count();
    let ct: Vec<&str> = cand.split_whitespace().collect();
    let tt: Vec<&str> = target.split_whitespace().collect();
    let shared_tokens = ct.iter().filter(|t| tt.contains(t)).count();
    let bigrams = char_bigrams(cand)
        .iter()
        .filter(|bg| want.contains(bg))
        .count();
    prefix * 3 + shared_tokens * 5 + bigrams * 2
}

fn nearest_line(hay: &[String], needle: &[&str]) -> Option<(usize, usize)> {
    let target = needle.iter().find(|l| !l.trim().is_empty())?.trim().to_string();
    if target.is_empty() {
        return None;
    }
    let want: HashSet<(char, char)> = char_bigrams(&target).into_iter().collect();
    let mut best: Option<(usize, usize)> = None;
    for (i, cand) in hay.iter().enumerate() {
        let score = similarity(&target, cand.trim(), &want);
        if score > 0 && best.map(|(_, s)| score > s).unwrap_or(true) {
            best = Some((i, score));
        }
    }
    best
}

fn not_found_error(
    rel: &str,
    section_no: usize,
    section_total: usize,
    hunk_no: usize,
    hunk_total: usize,
    hay: &[String],
    needle: &[&str],
    locator: Option<&str>,
) -> anyhow::Error {
    let first = needle
        .iter()
        .find(|l| !l.trim().is_empty())
        .map(|l| ellipsis(l, 120))
        .unwrap_or_else(|| "(none — the hunk had no context lines)".to_string());
    let hint = match nearest_line(hay, needle) {
        Some((i, _)) => format!(
            "closest line in the file: {} (`{}`)",
            i + 1,
            ellipsis(&hay[i], 120)
        ),
        None => format!("no similar line found (the file has {} lines)", hay.len()),
    };
    let anchor = match locator {
        Some(text) => format!("\n  the `@@ {}` anchor was not found either", ellipsis(text, 120)),
        None => String::new(),
    };
    anyhow!(
        "[Patch Failed] {rel}: section {section_no} of {section_total}, hunk {hunk_no} of \
         {hunk_total} could not be located — the file does not contain this context.\n  \
         expected first context line: `{first}`\n  {hint}{anchor}\n  \
         Nothing was written. Re-read the file and rebuild the hunk from its CURRENT content \
         (line endings are normalised for matching; indentation may drift)."
    )
}

// ---------------------------------------------------------------------------
// Text encoding
// ---------------------------------------------------------------------------

struct Decoded {
    text: String,
    has_bom: bool,
    crlf: bool,
}

fn decode(bytes: &[u8], rel: &str) -> Result<Decoded> {
    let has_bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
    let body: &[u8] = if has_bom { &bytes[3..] } else { bytes };
    let text = std::str::from_utf8(body).map_err(|e| {
        anyhow!(
            "[Patch Rejected] {rel} is not valid UTF-8 (first bad byte at offset {}). apply_patch \
             only edits UTF-8 text and will not re-encode a file; nothing was written.",
            e.valid_up_to()
        )
    })?;
    // v3.0.10: `crlf` was decided ONCE for the whole file (`contains("\r\n")`)
    // and then applied to every line on write, so a file that used CRLF in one
    // place and LF elsewhere came back with one ending everywhere: a one-line
    // change rewrote the bytes of every line it did not touch, and the diff
    // showed the whole file. `edit_file` and `multi_edit` refuse this case
    // (T-P2-44); apply_patch was the one that silently normalised, while both of
    // them told the caller to use apply_patch for exactly this.
    //
    // Normalising a mixed file is the user's decision, not a side effect of
    // replacing one line.
    let crlf_lines = text.matches("\r\n").count();
    let lf_lines = text.matches('\n').count().saturating_sub(crlf_lines);
    if crlf_lines > 0 && lf_lines > 0 {
        bail!(
            "[Patch Rejected] {rel} mixes CRLF and LF line endings ({crlf_lines} CRLF, \
             {lf_lines} LF). apply_patch re-encodes the whole file, so this patch would \
             change lines you did not touch. Nothing was written. Normalise the file's \
             endings first (e.g. `unix2dos` / `dos2unix`, or your editor's \
             \"convert line endings\"), then send the patch again."
        );
    }
    let crlf = crlf_lines > 0;
    let text = if crlf { text.replace("\r\n", "\n") } else { text.to_string() };
    Ok(Decoded { text, has_bom, crlf })
}

fn encode(text: &str, has_bom: bool, crlf: bool) -> Vec<u8> {
    let body = if crlf { text.replace('\n', "\r\n") } else { text.to_string() };
    let mut out = Vec::with_capacity(body.len() + 3);
    if has_bom {
        out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    out.extend_from_slice(body.as_bytes());
    out
}

fn split_lines(text: &str) -> (Vec<String>, bool) {
    if text.is_empty() {
        return (Vec::new(), false);
    }
    let trailing = text.ends_with('\n');
    let body = if trailing { &text[..text.len() - 1] } else { text };
    (body.split('\n').map(|s| s.to_string()).collect(), trailing)
}

fn join_lines(lines: &[String], trailing_nl: bool) -> String {
    let mut out = lines.join("\n");
    if trailing_nl && !lines.is_empty() {
        out.push('\n');
    }
    out
}

// ---------------------------------------------------------------------------
// Hunk application (in memory)
// ---------------------------------------------------------------------------

fn apply_hunk(
    file: &mut Vec<String>,
    hunk: &Hunk,
    cursor: &mut usize,
    rel: &str,
    section_no: usize,
    section_total: usize,
    hunk_no: usize,
    hunk_total: usize,
) -> Result<()> {
    let needle: Vec<&str> = hunk
        .lines
        .iter()
        .filter(|(kind, _)| *kind != LineKind::Add)
        .map(|(_, text)| text.as_str())
        .collect();
    if !hunk.lines.iter().any(|(kind, _)| *kind != LineKind::Context) {
        bail!(
            "[Patch Rejected] {rel}: section {section_no}, hunk {hunk_no} has no `+` or `-` line — \
             it would change nothing. Nothing was written."
        );
    }

    let mut start = *cursor;
    if let Some(locator) = hunk.locator.as_deref() {
        match find_locator(file, locator, start) {
            Some(i) => start = i,
            None => {
                return Err(not_found_error(
                    rel,
                    section_no,
                    section_total,
                    hunk_no,
                    hunk_total,
                    file,
                    &needle,
                    Some(locator),
                ))
            }
        }
    }

    // Addition-only hunk: insert after the `@` anchor line, or at EOF when the
    // hunk carries no anchor (documented in the module docs).
    if needle.is_empty() {
        let at = if hunk.locator.is_some() {
            (start + 1).min(file.len())
        } else {
            file.len()
        };
        let block: Vec<String> = hunk
            .lines
            .iter()
            .filter(|(kind, _)| *kind == LineKind::Add)
            .map(|(_, text)| text.clone())
            .collect();
        let n = block.len();
        let _ = file.splice(at..at, block);
        *cursor = at + n;
        return Ok(());
    }

    let mut found: Option<usize> = None;
    let mut hit_tol = Tolerance::Exact;
    for tol in [Tolerance::Exact, Tolerance::TrimEnd, Tolerance::Trim] {
        if let Some(i) = find_block(file, &needle, start, tol) {
            found = Some(i);
            hit_tol = tol;
            break;
        }
    }
    // v3.0.6 tool audit (T-P1-10): a block that matches more than once is a
    // GUESS, not a location. The cursor makes the SECOND hunk of a duplicated
    // block deterministic, but the first one still silently picks the earliest
    // occurrence — which is exactly the case where the model meant the other
    // one, and the reply ("Success, 1 file changed") reads like it landed where
    // it was asked to. Refuse instead, name every candidate line, and let
    // `@@ <a line from the block you mean>` turn the guess into a decision.
    if let Some(first) = found {
        let mut candidates = vec![first];
        let mut from = first + 1;
        while let Some(next) = find_block(file, &needle, from, hit_tol) {
            candidates.push(next);
            from = next + 1;
        }
        if candidates.len() > 1 {
            let lines: Vec<String> = candidates.iter().map(|i| (i + 1).to_string()).collect();
            bail!(
                "[Patch Ambiguous] {rel}: section {section_no}, hunk {hunk_no} matches {} places in the file (starting at lines {}). \
                 Nothing was written. Put `@@ <text from the block you mean>` directly above the hunk, or include more of the \
                 surrounding lines, so the patch says WHICH one it changes.",
                candidates.len(),
                lines.join(", ")
            );
        }
    }
    let Some(at) = found else {
        return Err(not_found_error(
            rel,
            section_no,
            section_total,
            hunk_no,
            hunk_total,
            file,
            &needle,
            hunk.locator.as_deref(),
        ));
    };

    let mut block: Vec<String> = Vec::with_capacity(hunk.lines.len());
    let mut k = 0usize;
    for (kind, text) in &hunk.lines {
        match kind {
            LineKind::Context => {
                // Keep the FILE's bytes: indentation drift must not be rewritten.
                block.push(file[at + k].clone());
                k += 1;
            }
            LineKind::Remove => k += 1,
            LineKind::Add => block.push(text.clone()),
        }
    }
    let old_len = needle.len();
    let new_len = block.len();
    let _ = file.splice(at..at + old_len, block);
    *cursor = at + new_len;
    Ok(())
}

// ---------------------------------------------------------------------------
// Unified diff
// ---------------------------------------------------------------------------

const DIFF_CONTEXT: usize = 3;
/// A changed middle larger than this falls back to "replace everything" rather
/// than allocating an LCS table (still a valid diff, just coarser).
const DIFF_LCS_CELL_CAP: usize = 250_000;

fn diff_middle(a: &[String], b: &[String]) -> Vec<(char, String)> {
    if a.is_empty() {
        return b.iter().map(|l| ('+', l.clone())).collect();
    }
    if b.is_empty() {
        return a.iter().map(|l| ('-', l.clone())).collect();
    }
    if a.len().saturating_mul(b.len()) > DIFF_LCS_CELL_CAP {
        let mut out: Vec<(char, String)> = a.iter().map(|l| ('-', l.clone())).collect();
        out.extend(b.iter().map(|l| ('+', l.clone())));
        return out;
    }
    let n = a.len();
    let m = b.len();
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut out: Vec<(char, String)> = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == b[j] {
            out.push((' ', a[i].clone()));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push(('-', a[i].clone()));
            i += 1;
        } else {
            out.push(('+', b[j].clone()));
            j += 1;
        }
    }
    while i < n {
        out.push(('-', a[i].clone()));
        i += 1;
    }
    while j < m {
        out.push(('+', b[j].clone()));
        j += 1;
    }
    out
}

/// Render a unified diff for one file. Returns the diff text plus the number of
/// added and removed lines (0/0 with an empty diff when nothing changed).
///
/// `created`/`deleted` choose the standard `/dev/null` side of the header, so the
/// reply is a diff a human (or `patch`) can read without guessing which side is
/// empty.
fn render_diff(
    rel: &str,
    old: &[String],
    new: &[String],
    created: bool,
    deleted: bool,
) -> (String, usize, usize) {
    render_diff_named(rel, rel, old, new, created, deleted)
}

/// [`render_diff`] for a file that also CHANGES NAME: the `---` header keeps
/// the old path and the `+++` header carries the new one, so the reply reads
/// like `git diff -M` for a rename.
fn render_diff_named(
    old_rel: &str,
    new_rel: &str,
    old: &[String],
    new: &[String],
    created: bool,
    deleted: bool,
) -> (String, usize, usize) {
    let prefix = old
        .iter()
        .zip(new.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let max_suffix = old.len().min(new.len()).saturating_sub(prefix);
    let mut suffix = 0usize;
    while suffix < max_suffix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }

    let mut all: Vec<(char, String)> = Vec::with_capacity(old.len().max(new.len()));
    for line in &old[..prefix] {
        all.push((' ', line.clone()));
    }
    all.extend(diff_middle(
        &old[prefix..old.len() - suffix],
        &new[prefix..new.len() - suffix],
    ));
    for line in &old[old.len() - suffix..] {
        all.push((' ', line.clone()));
    }

    let added = all.iter().filter(|(c, _)| *c == '+').count();
    let removed = all.iter().filter(|(c, _)| *c == '-').count();
    if added == 0 && removed == 0 {
        return (String::new(), 0, 0);
    }

    // 1-based line number of the line at each index, for both sides.
    let mut old_at = Vec::with_capacity(all.len() + 1);
    let mut new_at = Vec::with_capacity(all.len() + 1);
    let (mut o, mut n) = (1usize, 1usize);
    for (c, _) in &all {
        old_at.push(o);
        new_at.push(n);
        if *c != '+' {
            o += 1;
        }
        if *c != '-' {
            n += 1;
        }
    }
    old_at.push(o);
    new_at.push(n);

    let changes: Vec<usize> = all
        .iter()
        .enumerate()
        .filter(|(_, (c, _))| *c != ' ')
        .map(|(i, _)| i)
        .collect();

    let mut out = String::new();
    let old_name = if created { "/dev/null".to_string() } else { format!("a/{old_rel}") };
    let new_name = if deleted { "/dev/null".to_string() } else { format!("b/{new_rel}") };
    out.push_str(&format!("--- {old_name}\n+++ {new_name}\n"));
    let mut k = 0usize;
    while k < changes.len() {
        let start = changes[k].saturating_sub(DIFF_CONTEXT);
        let mut end = changes[k] + 1;
        while k + 1 < changes.len() && changes[k + 1] <= end + 2 * DIFF_CONTEXT {
            k += 1;
            end = changes[k] + 1;
        }
        end = (end + DIFF_CONTEXT).min(all.len());

        let old_count = all[start..end].iter().filter(|(c, _)| *c != '+').count();
        let new_count = all[start..end].iter().filter(|(c, _)| *c != '-').count();
        let old_start = if old_count == 0 {
            old_at[start].saturating_sub(1)
        } else {
            old_at[start]
        };
        let new_start = if new_count == 0 {
            new_at[start].saturating_sub(1)
        } else {
            new_at[start]
        };
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for (c, text) in &all[start..end] {
            out.push(*c);
            out.push_str(text);
            out.push('\n');
        }
        k += 1;
    }
    (out, added, removed)
}

// ---------------------------------------------------------------------------
// Plan: parse + locate + render everything, write nothing
// ---------------------------------------------------------------------------

struct Entry {
    /// Where the new content lands: the section's own path, or the
    /// `*** Move to:` target.
    rel: String,
    abs: PathBuf,
    /// Current bytes, `None` when the section creates the file.
    original: Option<Vec<u8>>,
    /// Bytes to write, `None` when the section deletes the file.
    new_bytes: Option<Vec<u8>>,
    diff: String,
    added: usize,
    removed: usize,
    unchanged: bool,
    label: char,
    /// Set for a `*** Move to:` section: the file this entry renames AWAY.
    moved_from: Option<MovedFrom>,
}

/// The source side of a `*** Move to:` entry.
struct MovedFrom {
    rel: String,
    abs: PathBuf,
}

/// A fully resolved patch. Nothing on disk has changed yet: every context was
/// located and every new content was computed and syntax-checked.
pub struct PatchPlan {
    entries: Vec<Entry>,
}

impl PatchPlan {
    /// Every file this plan will touch (read-only accessor for the write gate).
    ///
    /// A move contributes BOTH sides: the destination it creates and the
    /// source it takes away, so the gate and `journal::pre_image` see the
    /// rename as the one operation it is.
    pub fn target_paths(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            out.push(entry.abs.clone());
            if let Some(from) = &entry.moved_from {
                out.push(from.abs.clone());
            }
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn file_exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Parse and resolve a patch against `base`, WITHOUT writing anything.
pub fn plan_patch(base: &Path, patch: &str) -> Result<PatchPlan> {
    let sections = parse_patch(patch)?;
    let total = sections.len();
    let mut entries: Vec<Entry> = Vec::with_capacity(total);
    // v3.0.6 tool audit (T-P0-1), second layer: the parser compares spellings,
    // this compares the RESOLVED files, so a case-only difference (one file on
    // NTFS/APFS) or a symlinked path cannot slip through either. Nothing has
    // been written at this point.
    let mut resolved: Vec<(PathBuf, String)> = Vec::with_capacity(total);

    for (idx, section) in sections.iter().enumerate() {
        let section_no = idx + 1;
        let rel_path = clean_rel_path(section.raw_path(), &format!("section {section_no}"))?;
        let abs = base.join(&rel_path);
        // Defence in depth: `clean_rel_path` already removed `..`, so this can
        // only fire if that rule regresses.
        if !abs.starts_with(base) {
            bail!(
                "[Patch Rejected] section {section_no}: `{}` escapes {}.",
                rel_path.display(),
                base.display()
            );
        }
        if abs.is_dir() {
            bail!(
                "[Patch Rejected] section {section_no}: `{}` is a directory; apply_patch only \
                 edits files.",
                rel_path.display()
            );
        }
        let rel = rel_path.to_string_lossy().replace('\\', "/");

        // v3.0.6 tool audit (T-P0-5): a credential file is never read, written,
        // moved or deleted — and the refusal happens while PLANNING, before a
        // single byte is loaded, so neither the new content nor the unified diff
        // can carry `.env` / `id_rsa` / `*.pem` text into the model's context.
        // (The policy itself lives in `path_policy`; this is the call site.)
        if let Some(kind) = crate::path_policy::refusal(&abs) {
            bail!(
                "[Patch Rejected] section {section_no}: `{rel}` is a {} — apply_patch never \
                 reads or writes one, and refused before loading it. If you need a value from \
                 it, ask the user for the key name instead of patching the file. Nothing was \
                 written.",
                kind.reason()
            );
        }

        if let Some((_, first)) = resolved
            .iter()
            .find(|(path, _)| crate::path_policy::same_file(path, &abs))
        {
            bail!(
                "[Patch Rejected] section {section_no}: `{rel}` and `{first}` resolve to the \
                 same file (a case-only difference is one file on this filesystem, and a symlink \
                 is its target). A file may only be touched once per patch — merge the sections. \
                 Nothing was written."
            );
        }
        resolved.push((abs.clone(), rel.clone()));

        // P2-31: a `*** Move to:` target is a path this patch CREATES, so it
        // must take part in the SAME resolved-identity check. The parser-level
        // check above only compares normalised spellings; on a case-insensitive
        // volume `Move to: B.txt` and `Add File: b.txt` are one file there, and
        // both sections would have been planned against independent pre-images:
        // the second write silently replaced the first section's content while
        // the reply said Success. Register the destination (and refuse a
        // collision) before anything is read or written. A move onto its own
        // path is left to plan_update, which has a clearer message for it.
        if let Some(raw_dest) = section.move_target() {
            let dest_path = clean_rel_path(
                raw_dest,
                &format!("section {section_no} `*** Move to:` target"),
            )?;
            let dest_abs = base.join(&dest_path);
            let own = dest_abs == abs || crate::path_policy::same_file(&dest_abs, &abs);
            if !own {
                if let Some((_, first)) = resolved
                    .iter()
                    .find(|(path, _)| crate::path_policy::same_file(path, &dest_abs))
                {
                    let dest_rel = dest_path.to_string_lossy().replace('\\', "/");
                    bail!(
                        "[Patch Rejected] section {section_no}: `*** Move to: {dest_rel}` and \
                         `{first}` resolve to the same file (a case-only difference is one file \
                         on this filesystem, and a symlink is its target). A file may only be \
                         touched once per patch — merge the sections. Nothing was written."
                    );
                }
                resolved.push((
                    dest_abs,
                    dest_path.to_string_lossy().replace('\\', "/"),
                ));
            }
        }

        let entry = match section {
            Section::Update { hunks, move_to, .. } => {
                plan_update(base, section_no, total, &rel, abs, move_to.as_deref(), hunks)?
            }
            Section::Add { lines, .. } => plan_add(section_no, &rel, abs, lines)?,
            Section::Delete { .. } => plan_delete(section_no, &rel, abs)?,
        };
        entries.push(entry);
    }

    Ok(PatchPlan { entries })
}

fn plan_update(
    base: &Path,
    section_no: usize,
    section_total: usize,
    rel: &str,
    abs: PathBuf,
    move_to: Option<&str>,
    hunks: &[Hunk],
) -> Result<Entry> {
    if !file_exists(&abs) {
        let tail = if move_to.is_some() {
            " `*** Move to:` renames a file that already exists; use `*** Add File:` to create one."
        } else {
            " Use `*** Add File:` to create it."
        };
        bail!(
            "[Patch Failed] section {section_no} (`{rel}`): `*** Update File:` targets a file that \
             does not exist.{tail} Nothing was written."
        );
    }
    let original = std::fs::read(&abs)
        .map_err(|e| anyhow!("[Patch Failed] section {section_no} (`{rel}`): cannot read: {e}"))?;
    let decoded = decode(&original, rel)?;

    // Resolve the destination BEFORE locating any hunk: a move that cannot be
    // honoured must fail on the move, not on a context line, and it must fail
    // before anything is written (it already has: this is still phase 1).
    let (dest_rel, dest_abs, moved_from) = match move_to {
        None => (rel.to_string(), abs.clone(), None),
        Some(raw_dest) => {
            let dest_path = clean_rel_path(
                raw_dest,
                &format!("section {section_no} `*** Move to:` target"),
            )?;
            let dest_abs = base.join(&dest_path);
            if !dest_abs.starts_with(base) {
                bail!(
                    "[Patch Rejected] section {section_no}: `*** Move to: {raw_dest}` escapes {}.",
                    base.display()
                );
            }
            let dest_rel = dest_path.to_string_lossy().replace('\\', "/");
            // The DESTINATION is a file this call creates: the same credential
            // rule as the source, checked before the source is even read.
            if let Some(kind) = crate::path_policy::refusal(&dest_abs) {
                bail!(
                    "[Patch Rejected] section {section_no}: `*** Move to: {dest_rel}` would \
                     create a {}, and apply_patch never writes one. Nothing was written.",
                    kind.reason()
                );
            }
            // `same_file` also catches a case-only rename on a case-insensitive
            // volume (macOS/Windows): there the write-then-trash pair would
            // address ONE inode and the "new" file would be trashed with the
            // old name. Refusing is the safe answer, not a limitation.
            if dest_abs == abs || crate::path_policy::same_file(&dest_abs, &abs) {
                bail!(
                    "[Patch Rejected] section {section_no} (`{rel}`): `*** Move to: {dest_rel}` \
                     names the file it is moving (a case-only difference is the same file on a \
                     case-insensitive volume). Give a different path, or drop the directive. \
                     Nothing was written."
                );
            }
            if file_exists(&dest_abs) {
                bail!(
                    "[Patch Rejected] section {section_no} (`{rel}` -> `{dest_rel}`): the \
                     `*** Move to:` target already exists. A move never overwrites an existing \
                     file — delete it or move it elsewhere in another patch, then retry. \
                     Nothing was written; `{rel}` is unchanged."
                );
            }
            (
                dest_rel,
                dest_abs,
                Some(MovedFrom { rel: rel.to_string(), abs: abs.clone() }),
            )
        }
    };

    let (mut lines, trailing_nl) = split_lines(&decoded.text);
    let trailing_out = trailing_nl || decoded.text.is_empty();
    let hunk_total = hunks.len();
    let mut cursor = 0usize;
    for (hi, hunk) in hunks.iter().enumerate() {
        apply_hunk(
            &mut lines,
            hunk,
            &mut cursor,
            rel,
            section_no,
            section_total,
            hi + 1,
            hunk_total,
        )?;
    }
    let new_text = join_lines(&lines, trailing_out);
    // v1.0.117 (M5) syntax gate, run BEFORE the write: a patch that would leave
    // a Rust/JS/Python file syntactically damaged is rejected while nothing has
    // been written, instead of being written and rolled back. A move checks the
    // DESTINATION path, because that extension decides how the file is read.
    if let Err(issue) = crate::verify::check_text(&dest_abs, &new_text) {
        bail!(
            "[Patch Rejected] section {section_no}: {issue}. Nothing was written — the hunk \
             matched, but the result would not parse."
        );
    }
    let new_bytes = encode(&new_text, decoded.has_bom, decoded.crlf);

    let (old_lines, _) = split_lines(&decoded.text);
    let (new_lines, _) = split_lines(&new_text);
    let (diff, added, removed) =
        render_diff_named(rel, &dest_rel, &old_lines, &new_lines, false, false);
    // A pure move changes bytes only by moving them: `unchanged` must stay
    // FALSE so the commit still writes the destination and trashes the source.
    let unchanged = moved_from.is_none() && new_bytes == original;
    Ok(Entry {
        rel: dest_rel,
        abs: dest_abs,
        original: Some(original),
        new_bytes: Some(new_bytes),
        diff,
        added,
        removed,
        unchanged,
        label: if moved_from.is_some() { 'R' } else { 'M' },
        moved_from,
    })
}

fn plan_add(section_no: usize, rel: &str, abs: PathBuf, lines: &[String]) -> Result<Entry> {
    if file_exists(&abs) {
        bail!(
            "[Patch Rejected] section {section_no} (`{rel}`): `*** Add File:` targets a file that \
             already exists. Use `*** Update File:` for an existing file. Nothing was written."
        );
    }
    let mut text = lines.join("\n");
    if !lines.is_empty() {
        text.push('\n');
    }
    if let Err(issue) = crate::verify::check_text(&abs, &text) {
        bail!(
            "[Patch Rejected] section {section_no}: {issue}. Nothing was written — the added \
             content would not parse."
        );
    }
    let new_bytes = text.into_bytes();
    let (diff, added, _removed) = render_diff(rel, &[], lines, true, false);
    Ok(Entry {
        rel: rel.to_string(),
        abs,
        original: None,
        new_bytes: Some(new_bytes),
        diff,
        added,
        removed: 0,
        unchanged: false,
        label: 'A',
        moved_from: None,
    })
}

fn plan_delete(section_no: usize, rel: &str, abs: PathBuf) -> Result<Entry> {
    if !file_exists(&abs) {
        bail!(
            "[Patch Failed] section {section_no} (`{rel}`): `*** Delete File:` targets a file that \
             does not exist. Nothing was written."
        );
    }
    let original = std::fs::read(&abs)
        .map_err(|e| anyhow!("[Patch Failed] section {section_no} (`{rel}`): cannot read: {e}"))?;
    let decoded = decode(&original, rel)?;
    let (old_lines, _) = split_lines(&decoded.text);
    let (diff, _added, removed) = render_diff(rel, &old_lines, &[], false, true);
    Ok(Entry {
        rel: rel.to_string(),
        abs,
        original: Some(original),
        new_bytes: None,
        diff,
        added: 0,
        removed,
        unchanged: false,
        label: 'D',
        moved_from: None,
    })
}

// ---------------------------------------------------------------------------
// Commit
// ---------------------------------------------------------------------------

enum Undo {
    Restore { path: PathBuf, bytes: Vec<u8> },
    Remove { path: PathBuf },
}

fn write_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if crate::util::is_symlink(path) {
        std::fs::write(path, bytes)
    } else {
        crate::util::write_atomic(path, bytes)
    }
}

/// The sentence that follows a failed commit.
///
/// v3.0.6 tool audit (T-P1-11): the caller keyed the message on `restored > 0`,
/// so a PARTIAL rollback (one of three files written back, two not) still
/// claimed "the tree is unchanged". A caller that trusts that sentence stops
/// looking, and the half-applied tree is what gets committed. Only a rollback
/// that restored EVERY written file may claim the tree is unchanged.
fn rollback_note(attempted: usize, restored: usize, targets: &[PathBuf]) -> String {
    if attempted == 0 {
        return "No file was written.".to_string();
    }
    if restored == attempted {
        return format!("Rolled back {restored} already-written file(s); the tree is unchanged.");
    }
    let paths: Vec<String> = targets.iter().map(|p| p.display().to_string()).collect();
    format!(
        "WARNING: only {restored} of {attempted} already-written file(s) could be rolled back — the tree is NOT in its original state. Inspect and repair these paths before retrying: {}. Every one of them has a pre-image in the task journal, so the task undo (or git) can finish the rollback.",
        paths.join(", ")
    )
}

fn rollback(undo: &[Undo]) -> usize {
    let mut restored = 0usize;
    for step in undo.iter().rev() {
        let ok = match step {
            Undo::Restore { path, bytes } => write_bytes(path, bytes).is_ok(),
            Undo::Remove { path } => std::fs::remove_file(path).is_ok(),
        };
        if ok {
            restored += 1;
        }
    }
    restored
}

/// Write a resolved plan. All-or-nothing.
pub fn apply_plan(plan: PatchPlan) -> Result<String> {
    if plan.entries.is_empty() {
        bail!("apply_patch: the plan is empty.");
    }

    // Write-ahead undo pre-images for everything that already exists, BEFORE
    // the first byte is written (same order as smart_apply / delete_file).
    let targets = plan.target_paths();
    let pre = crate::journal::pre_image(&targets);

    let mut undo: Vec<Undo> = Vec::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    let mut rows: Vec<String> = Vec::new();
    let mut diffs: Vec<String> = Vec::new();

    for entry in &plan.entries {
        let result: Result<()> = (|| match &entry.new_bytes {
            Some(bytes) => {
                if entry.unchanged {
                    return Ok(());
                }
                // Create missing parent directories (Add File into a new
                // folder, or a move into one). Remember them so a rollback
                // can clean up.
                if let Some(parent) = entry.abs.parent() {
                    if !parent.as_os_str().is_empty() && !parent.exists() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| anyhow!("cannot create {}: {e}", parent.display()))?;
                        created_dirs.push(parent.to_path_buf());
                    }
                }
                // The destination is written FIRST, so a crash between the two
                // halves of a move leaves both copies on disk (recoverable),
                // never neither.
                write_bytes(&entry.abs, bytes)
                    .map_err(|e| anyhow!("cannot write {}: {e}", entry.abs.display()))?;
                super::file_session::record_write(&entry.abs, bytes);
                match (&entry.moved_from, &entry.original) {
                    // A move CREATES its destination: undo removes it again.
                    (Some(_), _) => undo.push(Undo::Remove { path: entry.abs.clone() }),
                    (None, Some(before)) => undo.push(Undo::Restore {
                        path: entry.abs.clone(),
                        bytes: before.clone(),
                    }),
                    (None, None) => undo.push(Undo::Remove { path: entry.abs.clone() }),
                }
                if let Some(from) = &entry.moved_from {
                    // T-P2-49: a rename keeps the file mode; write-then-trash
                    // does not — an executable script came back 0644 after a
                    // `*** Move to:`. The destination inherits the source mode
                    // before the source leaves the tree.
                    if let Ok(meta) = std::fs::metadata(&from.abs) {
                        let _ = std::fs::set_permissions(&entry.abs, meta.permissions());
                    }
                    let task = crate::journal::current_task();
                    let bucket: &str = if task.is_empty() { "untracked" } else { task.as_str() };
                    // Registered BEFORE the trash attempt: a copy-fallback
                    // trash that dies midway must still be repaired by the
                    // rollback, not only by the journal manifest.
                    undo.push(Undo::Restore {
                        path: from.abs.clone(),
                        bytes: entry.original.clone().unwrap_or_default(),
                    });
                    // The source leaves the tree through the trash, exactly like
                    // `*** Delete File:` — a move is never a hard delete.
                    let trash = crate::journal::trash_path(&from.abs, bucket).ok_or_else(|| {
                        anyhow!(
                            "could not move {} to the trash, so the move was not applied",
                            from.abs.display()
                        )
                    })?;
                    let _ = crate::journal::record_trash(bucket, &from.abs, &trash);
                }
                Ok(())
            }
            None => {
                // Delete: move to the trash so it stays undoable.
                let task = crate::journal::current_task();
                let bucket: &str = if task.is_empty() { "untracked" } else { task.as_str() };
                let trash = crate::journal::trash_path(&entry.abs, bucket)
                    .ok_or_else(|| anyhow!("could not move {} to the trash", entry.abs.display()))?;
                let _ = crate::journal::record_trash(bucket, &entry.abs, &trash);
                undo.push(Undo::Restore {
                    path: entry.abs.clone(),
                    bytes: entry.original.clone().unwrap_or_default(),
                });
                Ok(())
            }
        })();

        if let Err(e) = result {
            let attempted = undo.len();
            let restored = rollback(&undo);
            for dir in created_dirs.iter().rev() {
                let _ = std::fs::remove_dir(dir);
            }
            // v3.0.6 tool audit (T-P1-11): the old message keyed on
            // `restored > 0`, so a PARTIAL rollback (one of three files
            // written back, two not) still claimed "the tree is unchanged".
            // A caller that trusts that sentence stops looking, and the
            // half-applied tree is what gets committed. Only a rollback that
            // restored EVERY written file may claim the tree is unchanged.
            let note = rollback_note(attempted, restored, &plan.target_paths());
            bail!("[Patch Failed] {} — {e}. {note}", entry.rel);
        }

        if let Some(from) = &entry.moved_from {
            if entry.added == 0 && entry.removed == 0 {
                rows.push(format!("R {} -> {} (content unchanged)", from.rel, entry.rel));
            } else {
                rows.push(format!(
                    "R {} -> {} (+{} -{})",
                    from.rel, entry.rel, entry.added, entry.removed
                ));
            }
        } else if entry.unchanged {
            rows.push(format!("  {} (no change)", entry.rel));
        } else {
            rows.push(format!(
                "{} {} (+{} -{})",
                entry.label, entry.rel, entry.added, entry.removed
            ));
        }
        if !entry.diff.is_empty() {
            diffs.push(entry.diff.clone());
        }
    }

    let changed = plan.entries.iter().filter(|e| !e.unchanged).count();
    let mut out = format!(
        "Success. {changed} file(s) changed in one atomic patch ({} section(s)).\n{}",
        plan.entries.len(),
        rows.join("\n")
    );
    if let Some(warning) = pre.warning() {
        out.push_str(&format!("\n{warning}"));
    }
    if !diffs.is_empty() {
        out.push('\n');
        out.push_str(&diffs.join("\n"));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Tool
// ---------------------------------------------------------------------------

pub struct ApplyPatchTool;

impl Tool for ApplyPatchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "apply_patch".into(),
            description: "Apply a FREEFORM patch: raw `*** Begin Patch` text (NOT JSON). \
                One call edits several files, and creates, deletes or MOVES files, \
                atomically (all-or-nothing), locates hunks by context (CRLF- and \
                indentation-tolerant) and answers with a real unified diff. Preferred over \
                write_file / multi_edit for multi-file or multi-hunk changes, and over delete + \
                add when renaming a file."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["patch"],
                serde_json::json!({
                    "patch": {
                        "type": "string",
                        "description": "The ENTIRE patch as one raw string: it starts with `*** Begin Patch` and ends with `*** End Patch`. This one string is the only argument — do not send a path, an object of edits, a JSON-escaped document or a fenced code block. Lines are `*** Update File: <path>`, `*** Add File: <path>`, `*** Delete File: <path>`, `@@ [locator]`, and then ` context`, `-removed`, `+added`. Paths are relative to the workspace root. To RENAME a file, put `*** Move to: <new path>` inside its `*** Update File:` section: with hunks it renames and edits in one call, without hunks it is a pure move, and the new path must not already exist (a move never overwrites — git then sees one rename, not a delete plus an add). One file may appear in only one section per patch (merge its hunks)."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let patch = args.get("patch").and_then(|v| v.as_str()).unwrap_or("");
        if patch.trim().is_empty() {
            return Err(anyhow!(
                "apply_patch: missing 'patch' — pass the ENTIRE FREEFORM patch text as one string \
                 (`*** Begin Patch` … `*** End Patch`). Do not wrap it in JSON and do not pass a \
                 path or an edits array."
            ));
        }
        if patch.trim_start().starts_with('{') {
            return Err(anyhow!(
                "apply_patch: this tool takes FREEFORM patch TEXT, not a JSON object. Put the raw \
                 patch text — starting with `*** Begin Patch` — in the 'patch' string as-is."
            ));
        }

        let base = crate::sandbox::Policy::current().workspace().to_path_buf();
        // Phase 1: parse + validate + locate + render. Nothing is written.
        let plan = plan_patch(&base, patch)?;
        // Phase 2: the in-process write gate, still before any write.
        for target in plan.target_paths() {
            crate::sandbox::guard_write(&target)?;
        }
        // Phase 3: commit.
        apply_plan(plan)
    }
}

// ---------------------------------------------------------------------------
// Unit tests (the integration suite lives in tests/v110_apply_patch.rs)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// The refusal text of a patch that must NOT be accepted. (`unwrap_err`
    /// needs `Debug` on the success type, and a plan is not worth printing.)
    fn refused(base: &Path, patch: &str) -> String {
        match plan_patch(base, patch) {
            Ok(_) => panic!("the patch was accepted but must be refused: {patch}"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn spec_is_one_freeform_string_named_patch() {
        let spec = ApplyPatchTool.spec();
        assert_eq!(spec.name, "apply_patch");
        let desc = spec.description.to_uppercase();
        assert!(desc.contains("FREEFORM"), "description must say FREEFORM: {}", spec.description);
        assert!(desc.contains("NOT JSON"), "description must say NOT JSON: {}", spec.description);
        let required: Vec<&str> = spec.parameters["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(required, vec!["patch"], "the only argument is the patch string");
        assert_eq!(spec.parameters["properties"]["patch"]["type"], "string");
    }

    #[test]
    fn paths_are_confined_to_the_workspace() {
        assert!(clean_rel_path("src/main.rs", "t").is_ok());
        assert!(clean_rel_path("./src/./main.rs", "t").is_ok());
        assert!(clean_rel_path(r"..\escape.txt", "t").is_err());
        assert!(clean_rel_path("a/../../escape.txt", "t").is_err());
        assert!(clean_rel_path("/etc/passwd", "t").is_err());
        assert!(clean_rel_path("C:/Windows/x.txt", "t").is_err());
        assert!(clean_rel_path("src/dir/", "t").is_err());
        assert!(clean_rel_path("", "t").is_err());
        assert!(clean_rel_path("..", "t").is_err());
    }

    #[test]
    fn parser_rejects_a_missing_end_marker() {
        let err = parse_patch("*** Begin Patch\n*** Add File: a.txt\n+x\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("*** End Patch"), "{err}");
    }

    #[test]
    fn parser_requires_the_begin_marker() {
        let err = parse_patch("--- a/x\n+++ b/x\n").unwrap_err().to_string();
        assert!(err.contains("*** Begin Patch"), "{err}");
    }

    #[test]
    fn diff_shows_context_and_changed_lines() {
        let old: Vec<String> = ["a", "b", "c", "d", "e"].iter().map(|s| s.to_string()).collect();
        let new: Vec<String> = ["a", "b", "C", "d", "e"].iter().map(|s| s.to_string()).collect();
        let (diff, added, removed) = render_diff("f.txt", &old, &new, false, false);
        assert_eq!((added, removed), (1, 1), "{diff}");
        assert!(diff.starts_with("--- a/f.txt\n+++ b/f.txt\n@@"), "{diff}");
        assert!(diff.contains("\n-c\n+C\n"), "{diff}");
        assert!(diff.contains("\n b\n"), "context lines keep their leading space: {diff}");
    }

    #[test]
    fn diff_of_identical_content_is_empty() {
        let lines: Vec<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
        let (diff, added, removed) = render_diff("f.txt", &lines, &lines, false, false);
        assert!(diff.is_empty());
        assert_eq!((added, removed), (0, 0));
    }

    /// T-P0-1: `./a.txt` and `a.txt` are ONE file. The old guard compared raw
    /// strings, so both sections passed; each was planned against the same
    /// original bytes, and the second write discarded the first section's hunk
    /// while the reply still said "2 file(s) changed". Now the patch is refused
    /// before anything is read.
    #[test]
    fn duplicate_section_by_normalised_path_is_refused_and_nothing_is_written() {
        let dir = std::env::temp_dir().join(format!("close_patch_dup_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        let patch = "*** Begin Patch\n*** Update File: a.txt\n@@\n-one\n+ONE\n*** Update File: ./a.txt\n@@\n-two\n+TWO\n*** End Patch\n";
        let err = refused(&dir, patch);
        assert!(err.contains("name the same file"), "expected the normalised-path refusal: {err}");
        assert!(err.contains("./a.txt"), "both spellings must be named so the model can see why: {err}");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\ntwo\n", "the tree must be untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T-P0-1, the Move variant: two sections renaming the same source used to
    /// leave BOTH destinations on disk, the source in the trash, and a Success
    /// reply. Refused now, with the source intact.
    #[test]
    fn two_moves_of_one_source_are_refused_instead_of_losing_the_file() {
        let dir = std::env::temp_dir().join(format!("close_patch_dup_move_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "payload\n").unwrap();
        let patch = "*** Begin Patch\n*** Update File: ./a.txt\n*** Move to: b.txt\n*** Update File: a.txt\n*** Move to: c.txt\n*** End Patch\n";
        let err = refused(&dir, patch);
        assert!(err.contains("name the same file"), "expected the normalised-path refusal: {err}");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "payload\n", "the source must survive");
        assert!(!dir.join("b.txt").exists() && !dir.join("c.txt").exists(), "no destination may be created");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T-P0-5: a credential file is refused for EVERY section kind, and the
    /// refusal is raised before the file is read, so the reply cannot carry the
    /// key the diff would otherwise echo.
    #[test]
    fn a_credential_file_is_refused_by_every_section_kind_before_it_is_read() {
        let dir = std::env::temp_dir().join(format!("close_patch_cred_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".env"), "OPENAI_API_KEY=sk-live-SENTINEL\n").unwrap();
        std::fs::write(dir.join("id_rsa"), "-----BEGIN PRIVATE KEY-----\nSENTINEL\n").unwrap();
        let cases = [
            "*** Begin Patch\n*** Update File: .env\n@@\n-OPENAI_API_KEY=sk-live-SENTINEL\n+OPENAI_API_KEY=redacted\n*** End Patch\n",
            "*** Begin Patch\n*** Delete File: .env\n*** End Patch\n",
            "*** Begin Patch\n*** Add File: keys/server.pem\n+CERT\n*** End Patch\n",
            "*** Begin Patch\n*** Update File: id_rsa\n*** Move to: stolen.txt\n*** End Patch\n",
        ];
        for patch in cases {
            let err = refused(&dir, patch);
            assert!(err.contains("credential file"), "expected a credential refusal for {patch:?}, got: {err}");
            assert!(!err.contains("SENTINEL"), "the refusal must not echo the content: {err}");
        }
        assert_eq!(std::fs::read_to_string(dir.join(".env")).unwrap(), "OPENAI_API_KEY=sk-live-SENTINEL\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T-P2-47: a context line that begins with a space is TEXT, even when the
    /// text is `*** Move to: ...`. It used to be read as a directive and renamed
    /// the file the patch was only supposed to edit.
    #[test]
    fn a_context_line_that_looks_like_a_directive_stays_context() {
        let dir = std::env::temp_dir().join(format!("close_patch_ctx_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), "intro\n *** Move to: other.txt\nend\n").unwrap();
        let patch = "*** Begin Patch\n*** Update File: notes.txt\n@@\n *** Move to: other.txt\n-end\n+END\n*** End Patch\n";
        let plan = plan_patch(&dir, patch).expect("the patch must apply");
        assert_eq!(plan.entries.len(), 1);
        assert_eq!(plan.entries[0].rel, "notes.txt", "no rename may happen");
        assert!(plan.entries[0].moved_from.is_none(), "there is no move in this patch");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T-P1-10: a hunk whose context matches two places used to change the
    /// first one and answer Success — the wrong edit, reported as the right one.
    #[test]
    fn a_hunk_that_matches_two_places_is_refused_not_guessed() {
        let dir = std::env::temp_dir().join(format!("close_patch_amb_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("d.txt"), "same\nmid\nsame\n").unwrap();
        let patch = "*** Begin Patch\n*** Update File: d.txt\n@@\n same\n+extra\n*** End Patch\n";
        let err = refused(&dir, patch);
        assert!(err.contains("Patch Ambiguous"), "{err}");
        assert!(err.contains("2 places"), "the count must be stated: {err}");
        assert!(err.contains("lines 1, 3"), "every candidate line must be named: {err}");
        assert_eq!(std::fs::read_to_string(dir.join("d.txt")).unwrap(), "same\nmid\nsame\n", "nothing may be written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ...and an `@@` anchor still selects ONE occurrence, so the ambiguity
    /// refusal never traps a caller that says which block it means.
    #[test]
    fn an_anchor_resolves_the_ambiguity() {
        let dir = std::env::temp_dir().join(format!("close_patch_amb_ok_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("d.txt"), "same\nmid\nsame\n").unwrap();
        let patch = "*** Begin Patch\n*** Update File: d.txt\n@@ mid\n same\n+extra\n*** End Patch\n";
        let plan = plan_patch(&dir, patch).expect("the anchored hunk must apply");
        assert_eq!(plan.entries.len(), 1);
        assert_eq!(plan.entries[0].added, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T-P1-11: only a COMPLETE rollback may claim the tree is unchanged.
    #[test]
    fn a_partial_rollback_does_not_claim_the_tree_is_unchanged() {
        let targets = vec![PathBuf::from("a.txt"), PathBuf::from("b.txt"), PathBuf::from("c.txt")];
        let complete = rollback_note(3, 3, &targets);
        assert!(complete.contains("the tree is unchanged"), "{complete}");
        let nothing = rollback_note(0, 0, &targets);
        assert_eq!(nothing, "No file was written.");
        let partial = rollback_note(3, 2, &targets);
        assert!(partial.contains("NOT in its original state"), "{partial}");
        assert!(partial.contains("only 2 of 3"), "{partial}");
        assert!(!partial.contains("the tree is unchanged"), "{partial}");
        assert!(partial.contains("a.txt"), "the paths to repair must be named: {partial}");
    }

    #[test]
    fn crlf_and_bom_round_trip() {
        let bytes = b"\xEF\xBB\xBFa\r\nb\r\n";
        let d = decode(bytes, "f.txt").unwrap();
        assert!(d.has_bom && d.crlf);
        assert_eq!(d.text, "a\nb\n");
        assert_eq!(encode(&d.text, d.has_bom, d.crlf), bytes.to_vec());
    }

    /// v3.0.10: a file that uses CRLF in one place and LF elsewhere came back
    /// with ONE ending for the whole file, because `crlf` is decided once from
    /// `text.contains("\r\n")` and applied to every line on write. A one-line
    /// change therefore rewrote the bytes of every untouched line — and the
    /// refusal message `edit_file` / `multi_edit` print in the same situation
    /// points the caller HERE, claiming apply_patch "keeps the bytes of
    /// untouched lines". A mixed file is refused instead.
    #[test]
    fn a_file_that_mixes_crlf_and_lf_is_refused_not_normalised() {
        let dir = std::env::temp_dir().join(format!("close_patch_eol_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Two CRLF lines and one bare LF line: the untouched `alpha` line is
        // CRLF and the untouched `beta` line is LF, so any uniform rewrite
        // changes at least one of them.
        let original = b"alpha\r\nbeta\ngamma\n";
        std::fs::write(dir.join("mixed.txt"), original).unwrap();
        let patch = "*** Begin Patch\n*** Update File: mixed.txt\n@@\n-gamma\n+GAMMA\n*** End Patch\n";
        let err = refused(&dir, patch);
        assert!(
            err.contains("line endings"),
            "the refusal must name the reason: {err}"
        );
        assert!(
            err.contains("CRLF"),
            "the refusal must name the endings it found: {err}"
        );
        assert_eq!(
            std::fs::read(dir.join("mixed.txt")).unwrap(),
            original.to_vec(),
            "nothing may be written: the untouched lines must keep their bytes"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn p1_17_two_edits_six_lines_apart_merge_without_overlapping_context() {
        let old: Vec<String> = (1..=16).map(|i| format!("line-{i:02}")).collect();
        let mut new = old.clone();
        new[2] = "line-03-edited".to_string();
        new[8] = "line-09-edited".to_string();
        let (diff, added, removed) = render_diff("f.txt", &old, &new, false, false);
        assert_eq!((added, removed), (2, 2));
        assert_eq!(
            diff.matches("@@ -").count(),
            1,
            "edits with a 5-line gap must share one hunk instead of overlapping:\n{diff}"
        );
        assert_eq!(
            diff.matches(" line-06\n").count(),
            1,
            "a context line must not be duplicated across hunks:\n{diff}"
        );
        assert!(diff.contains("@@ -1,12 +1,12 @@"), "{diff}");
    }
}

#[cfg(test)]
mod p2b_p2_tests {
    use super::*;

    /// P2-31: Move-to destinations did not take part in the resolved same-file
    /// check. On a case-insensitive volume "Move to: B.TXT" plus
    /// "Add File: b.txt" name ONE file; both sections planned against separate
    /// pre-images and the second write silently replaced the first.
    #[test]
    fn p2_31_move_destination_joins_the_same_file_conflict_check() {
        if crate::path_policy::is_case_sensitive_fs() {
            // On a case-sensitive filesystem B.TXT and b.txt are genuinely two
            // files, so there is no collision to refuse.
            return;
        }
        let dir = std::env::temp_dir().join(format!("close_patch_p231_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "payload\n").unwrap();
        let patch = "*** Begin Patch\n*** Update File: a.txt\n*** Move to: B.TXT\n*** Add File: b.txt\n+other\n*** End Patch\n";
        let err = match plan_patch(&dir, patch) {
            Ok(_) => panic!("Move to B.TXT and Add File b.txt are one file here and must be refused"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("resolve to the same file"), "expected the resolved-identity refusal: {err}");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "payload\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
