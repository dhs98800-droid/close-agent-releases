//! v5.0.0 — model-authored event narrations (`[SAY]` lines).
//!
//! The model may explain an UNMAPPED event (a tool outside the built-in activity
//! table, an unknown protocol frame type) with one side note: a line that starts
//! with `[SAY]` followed by one plain sentence. The framework NEVER writes a
//! narration on the model's behalf; when the model stays silent nothing appears.
//!
//! Contract (shared by the GUI runtime and the CLI):
//!
//! * `[SAY]` is a line-start control line (same family as `[REFLECT]` /
//!   `[STEP_DONE:n]`): case-sensitive, only at the start of a line, extracted up
//!   to the end of that line. A `[SAY]` in the middle of a line is plain text.
//! * The extracted line is removed from the visible answer and never becomes a
//!   tool result or a model-context message.
//! * [hold_prefix] tells a streaming caller that the buffer ends in a possible
//!   partial `[SAY]` prefix or an unfinished `[SAY]` line, so it must hold that
//!   suffix for the next delta instead of streaming half a marker as prose.
//! * [sanitize_say] turns the raw text into one safe line: single line, no
//!   markdown, at most 160 characters, and whole-line rejection when any
//!   credential shape is present.
//! * [SayGuard] is the per-turn extraction-side anti-spam: at most 3 notes,
//!   duplicate / near-duplicate rejection, and drop counters.
//! * Invitations are deduplicated and rate-limited through [invite_allowed]:
//!   once per session per unknown tool name / event type, at most 2 per turn
//!   and 10 per session. The caller owns the per-turn counter; this module owns
//!   the per-session ledger.
//!
//! Everything model-visible here is English.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// Marker that starts a narration side-note line.
pub const SAY_MARKER: &str = "[SAY]";
/// Longest narration sentence kept after sanitisation, in characters.
pub const SAY_MAX_CHARS: usize = 160;
/// Most narrations kept in one turn (extraction side).
pub const SAY_MAX_PER_TURN: usize = 3;
/// Most invitations offered to the model in one turn.
pub const INVITE_MAX_PER_TURN: usize = 2;
/// Most invitations offered in one session.
pub const INVITE_MAX_PER_SESSION: usize = 10;

/// Length in bytes of the trailing suffix of `buf` that must be held back.
///
/// Held back when the buffer ends with:
/// 1. an unterminated `[SAY]` line (a complete line is extracted by
///    [extract_say] first), or
/// 2. a line-start strict prefix of `[SAY]` (`[`, `[S`, `[SA`, `[SAY`),
/// so the next delta can complete a split marker instead of streaming it.
pub fn held_tail_start(buf: &str) -> usize {
    // Find the start of the final, unterminated line.
    let last_line_start = buf.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let tail = &buf[last_line_start..];
    if tail.is_empty() {
        return buf.len();
    }
    if tail.starts_with(SAY_MARKER) {
        // An unfinished [SAY] line: hold from the line start until its newline.
        return last_line_start;
    }
    // A trailing suffix that could become "[SAY]".
    let bytes = tail.as_bytes();
    let marker = SAY_MARKER.as_bytes();
    let max = (marker.len() - 1).min(bytes.len());
    for k in (1..=max).rev() {
        if bytes[bytes.len() - k..] == marker[..k] {
            return buf.len() - k;
        }
    }
    buf.len()
}

/// True when `buf` ends in a partial `[SAY]` prefix or an unfinished `[SAY]`
/// line, i.e. a streaming caller must hold the tail for the next delta.
pub fn hold_prefix(buf: &str) -> bool {
    held_tail_start(buf) < buf.len()
}

/// Extract the first complete line that starts with `[SAY]`.
///
/// Case-sensitive; non-line-start occurrences are never extracted. Returns the
/// raw text after the marker (untrimmed; pass through [sanitize_say]) and
/// removes the whole line (including its newline) from `buf`. A `[SAY]` line
/// without a terminating newline is left in `buf` for the next delta.
pub fn extract_say(buf: &mut String) -> Option<String> {
    let bytes = buf.as_bytes();
    let mut line_start = 0usize;
    while line_start < bytes.len() {
        let Some(rel) = buf[line_start..].find('\n') else {
            break;
        };
        let line_end = line_start + rel;
        if let Some(rest) = buf[line_start..line_end].strip_prefix(SAY_MARKER) {
            let raw = rest.to_string();
            buf.drain(line_start..line_end + 1);
            return Some(raw);
        }
        line_start = line_end + 1;
    }
    None
}

/// Take a final `[SAY]` line that has no trailing newline (end of stream).
fn take_final_say_line(buf: &mut String) -> Option<String> {
    let line_start = buf.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let rest = buf[line_start..].strip_prefix(SAY_MARKER)?;
    let raw = rest.to_string();
    buf.truncate(line_start);
    Some(raw)
}

/// Split one complete text into visible text and raw `[SAY]` line bodies.
///
/// Handles a final `[SAY]` line without a trailing newline. Idempotent on the
/// visible output (it contains no line-start `[SAY]`).
pub fn split_say_lines(text: &str) -> (String, Vec<String>) {
    let mut buf = text.to_string();
    let mut says = Vec::new();
    while let Some(raw) = extract_say(&mut buf) {
        says.push(raw);
    }
    if let Some(raw) = take_final_say_line(&mut buf) {
        says.push(raw);
    }
    (buf, says)
}

/// Streaming splitter: feed deltas, get visible text plus raw `[SAY]` bodies.
///
/// The tail that [hold_prefix] flags is kept inside the stream and only
/// released once the next delta completes it (or [SayStream::finish] closes the
/// stream). [SayStream::push] returns raw bodies; pass them to [SayGuard].
#[derive(Debug, Default)]
pub struct SayStream {
    tail: String,
}

impl SayStream {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one delta. Returns `(visible_text, raw_say_lines)`.
    pub fn push(&mut self, chunk: &str) -> (String, Vec<String>) {
        self.tail.push_str(chunk);
        let mut says = Vec::new();
        while let Some(raw) = extract_say(&mut self.tail) {
            says.push(raw);
        }
        let cut = held_tail_start(&self.tail);
        let visible = self.tail[..cut].to_string();
        self.tail.drain(..cut);
        (visible, says)
    }

    /// Close the stream: release or extract whatever is still held.
    pub fn finish(&mut self) -> (String, Vec<String>) {
        let mut says = Vec::new();
        if let Some(raw) = take_final_say_line(&mut self.tail) {
            says.push(raw);
        }
        let visible = std::mem::take(&mut self.tail);
        (visible, says)
    }

    /// Bytes currently held for the next delta.
    pub fn held(&self) -> &str {
        &self.tail
    }
}

/// True for an ASCII hex digit.
fn is_hex(c: char) -> bool {
    c.is_ascii_hexdigit()
}

/// True when `text` contains a credential shape; the whole note is dropped.
///
/// Shapes: `sk-` (token boundary), `ghp_`, `AKIA`, `Bearer ` (any case),
/// a URL with `://user:pass@`, or a run of 32+ hex digits.
pub fn contains_secret_shape(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    // sk-... at a token boundary (so "task-" does not match).
    let bytes = lower.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find("sk-") {
        let at = from + rel;
        let boundary = at == 0
            || !bytes
                .get(at.wrapping_sub(1))
                .map(|b| b.is_ascii_alphanumeric())
                .unwrap_or(false);
        if boundary {
            return true;
        }
        from = at + 3;
    }
    if lower.contains("ghp_") || text.contains("AKIA") || lower.contains("bearer ") {
        return true;
    }
    // URL with inline credentials: scheme://user:pass@host
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find("://") {
        let auth_start = search + rel + 3;
        let rest = &lower[auth_start..];
        let auth_end = rest
            .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
            .unwrap_or(rest.len());
        let authority = &rest[..auth_end];
        if let Some(at) = authority.find('@') {
            if authority[..at].contains(':') {
                return true;
            }
        }
        search = auth_start;
    }
    // 32+ consecutive hex digits.
    let mut run = 0usize;
    for c in text.chars() {
        if is_hex(c) {
            run += 1;
            if run >= 32 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

/// Clean one raw `[SAY]` body into a safe single line.
///
/// 1. single-line, whitespace collapsed and trimmed;
/// 2. markdown removed: links keep their label, backticks / asterisks / heading
///    hashes are dropped;
/// 3. credential shapes reject the WHOLE note ([contains_secret_shape]);
/// 4. clipped to [SAY_MAX_CHARS] characters;
/// 5. empty or punctuation-only text becomes `None`.
pub fn sanitize_say(raw: &str) -> Option<String> {
    // 1) single line
    let mut one = String::new();
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !one.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            one.push(' ');
            pending_space = false;
        }
        one.push(ch);
    }
    let mut text = one.trim().to_string();
    if text.is_empty() {
        return None;
    }
    // 2) markdown: links [label](url) -> label
    while let Some(open) = text.find('[') {
        let Some(close_rel) = text[open..].find("](") else {
            break;
        };
        let label_end = open + close_rel;
        let Some(close_paren_rel) = text[label_end + 2..].find(')') else {
            break;
        };
        let url_end = label_end + 2 + close_paren_rel + 1;
        let label = text[open + 1..label_end].to_string();
        let url = text[label_end + 2..url_end - 1].to_string();
        text.replace_range(open..url_end, &format!("{label} {url}"));
    }
    // Heading hashes at line start and emphasis/backticks anywhere.
    let text = text
        .trim_start_matches('#')
        .trim()
        .replace(['`', '*'], "");
    // 3) credentials: reject the whole note
    if contains_secret_shape(&text) {
        return None;
    }
    // 4) length clip (chars)
    let mut text: String = text.chars().take(SAY_MAX_CHARS).collect();
    text = text.trim().to_string();
    // 5) require at least one alphanumeric character
    if !text.chars().any(|c| c.is_alphanumeric()) {
        return None;
    }
    Some(text)
}

/// Per-turn extraction-side anti-spam policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SayPolicy {
    /// Most notes kept in one turn.
    pub max_per_turn: usize,
    /// Near-duplicate Jaccard threshold, per mille.
    pub near_duplicate_permille: u32,
}

impl Default for SayPolicy {
    fn default() -> Self {
        Self {
            max_per_turn: SAY_MAX_PER_TURN,
            near_duplicate_permille: 800,
        }
    }
}

/// Drop counters for [SayGuard].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SayStats {
    pub emitted: usize,
    pub dropped_limit: usize,
    pub dropped_duplicate: usize,
    pub dropped_invalid: usize,
}

/// Extraction-side anti-spam for one turn: dedupe, cap, counters.
#[derive(Debug)]
pub struct SayGuard {
    policy: SayPolicy,
    kept: Vec<String>,
    stats: SayStats,
}

impl Default for SayGuard {
    fn default() -> Self {
        Self::new(SayPolicy::default())
    }
}

impl SayGuard {
    pub fn new(policy: SayPolicy) -> Self {
        Self {
            policy,
            kept: Vec::new(),
            stats: SayStats::default(),
        }
    }

    pub fn stats(&self) -> SayStats {
        self.stats
    }

    /// Accept one raw `[SAY]` body if it survives sanitisation, dedup and the
    /// per-turn cap. Returns the cleaned line to display.
    pub fn admit(&mut self, raw: &str) -> Option<String> {
        let Some(text) = sanitize_say(raw) else {
            self.stats.dropped_invalid += 1;
            return None;
        };
        if self.kept.iter().any(|prev| near_duplicate(prev, &text, self.policy.near_duplicate_permille)) {
            self.stats.dropped_duplicate += 1;
            return None;
        }
        if self.kept.len() >= self.policy.max_per_turn {
            self.stats.dropped_limit += 1;
            return None;
        }
        self.kept.push(text.clone());
        self.stats.emitted += 1;
        Some(text)
    }
}

/// Case-folded, punctuation-stripped form used for near-duplicate detection.
pub fn normalize_say(text: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        } else {
            pending_space = true;
        }
    }
    out
}

/// True when two notes are identical or near-identical (char-bigram Jaccard).
pub fn near_duplicate(a: &str, b: &str, threshold_permille: u32) -> bool {
    let na = normalize_say(a);
    let nb = normalize_say(b);
    if na.is_empty() || nb.is_empty() {
        return na == nb;
    }
    if na == nb {
        return true;
    }
    let ca: Vec<char> = na.chars().filter(|c| c.is_alphanumeric()).collect();
    let cb: Vec<char> = nb.chars().filter(|c| c.is_alphanumeric()).collect();
    if ca.len() < 4 || cb.len() < 4 {
        return false;
    }
    let ba: std::collections::BTreeSet<(char, char)> = ca.windows(2).map(|w| (w[0], w[1])).collect();
    let bb: std::collections::BTreeSet<(char, char)> = cb.windows(2).map(|w| (w[0], w[1])).collect();
    let inter = ba.intersection(&bb).count() as u64;
    let union = ba.union(&bb).count() as u64;
    union > 0 && inter * 1000 >= u64::from(threshold_permille) * union
}

/// True when `name` is a built-in tool (the 84 `BUILTIN_TOOL_NAMES` or a
/// legacy alias of one). MCP (`mcp__*`), plugin and self-evolved tools are NOT
/// built in — they are the primary unmapped-event invitation targets.
pub fn is_builtin_tool(name: &str) -> bool {
    crate::tools::BUILTIN_TOOL_NAMES.contains(&name)
        || crate::tools::alias_target(name).is_some()
}

/// True when `name` carries the MCP tool prefix (`mcp__<server>__<tool>`).
pub fn is_mcp_tool(name: &str) -> bool {
    name.starts_with("mcp__")
}

/// Invitation appended to a tool result when the tool is outside the built-in
/// activity table. One plain line; the model may answer with `[SAY]` or stay
/// silent. Never forces a narration.
pub fn tool_invitation(tool_name: &str) -> String {
    let safe: String = tool_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/'))
        .take(80)
        .collect();
    format!(
        "[narration] This tool (\"{safe}\") is not in the built-in activity table. If the user should know what you are doing and why, start a line with [SAY] followed by one plain sentence (no markdown, at most 140 characters, no file contents, no secrets). Otherwise just continue. Never invent actions you did not take."
    )
}

/// Invitation injected before the next model request for an unknown protocol
/// frame / loop-event type. Same wording contract as [tool_invitation].
pub fn event_invitation(event_type: &str) -> String {
    let safe: String = event_type
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/'))
        .take(80)
        .collect();
    format!(
        "[narration] Event \"{safe}\" has no UI mapping. If the user should know what you are doing and why, start a line with [SAY] followed by one plain sentence (no markdown, at most 140 characters, no file contents, no secrets). Otherwise just continue. Never invent actions you did not take."
    )
}

/// Per-session invitation ledger (process-wide, bounded).
#[derive(Debug, Default)]
struct InviteLedger {
    sessions: std::collections::HashMap<String, InviteSession>,
}

#[derive(Debug, Default)]
struct InviteSession {
    seen: HashSet<String>,
    total: usize,
}

fn invite_ledger() -> &'static Mutex<InviteLedger> {
    static LEDGER: OnceLock<Mutex<InviteLedger>> = OnceLock::new();
    LEDGER.get_or_init(|| Mutex::new(InviteLedger::default()))
}

/// Decide whether one invitation may be offered.
///
/// `session_key` scopes dedup and the per-session cap; `invite_key` is the
/// unknown tool name / event type (one invitation per key per session).
/// `turn_invites` is the caller-owned count already offered this turn and is
/// incremented when this call admits one.
///
/// Returns `false` when the key was already invited in this session, when the
/// per-turn cap ([INVITE_MAX_PER_TURN]) or the per-session cap
/// ([INVITE_MAX_PER_SESSION]) is reached.
pub fn invite_allowed(session_key: &str, invite_key: &str, turn_invites: &mut usize) -> bool {
    if session_key.is_empty() || invite_key.is_empty() {
        return false;
    }
    if *turn_invites >= INVITE_MAX_PER_TURN {
        return false;
    }
    let Ok(mut ledger) = invite_ledger().lock() else {
        return false;
    };
    if ledger.sessions.len() >= 256 && !ledger.sessions.contains_key(session_key) {
        // Drop the oldest-named entry (deterministic bound; never unbounded).
        if let Some(first) = ledger.sessions.keys().min().cloned() {
            ledger.sessions.remove(&first);
        }
    }
    let entry = ledger.sessions.entry(session_key.to_string()).or_default();
    if entry.total >= INVITE_MAX_PER_SESSION || entry.seen.contains(invite_key) {
        return false;
    }
    entry.total += 1;
    entry.seen.insert(invite_key.to_string());
    *turn_invites += 1;
    true
}

/// Test helper: forget every recorded invitation (integration tests that share
/// a session key across cases call this; production never needs it).
#[doc(hidden)]
pub fn reset_invites_for_tests() {
    if let Ok(mut ledger) = invite_ledger().lock() {
        ledger.sessions.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_only_complete_line_start_say_lines() {
        let mut buf = String::from("hello\n[SAY] Reading the config file\nworld\n");
        assert_eq!(extract_say(&mut buf).as_deref(), Some(" Reading the config file"));
        assert_eq!(buf, "hello\nworld\n");
        assert_eq!(extract_say(&mut buf), None);
    }

    #[test]
    fn ignores_non_line_start_and_lowercase_markers() {
        let mut buf = String::from("text [SAY] not line start\n[say] lower\n");
        assert_eq!(extract_say(&mut buf), None);
        assert_eq!(buf, "text [SAY] not line start\n[say] lower\n");
    }

    #[test]
    fn holds_partial_prefix_and_unfinished_say_line() {
        assert!(hold_prefix("done\n[SA"));
        assert!(hold_prefix("done\n[SAY] half a sentence"));
        assert!(!hold_prefix("done\n"));
        assert!(!hold_prefix("done\n[SAY] whole sentence\n"));
        assert_eq!(held_tail_start("abc[SA"), 3);
        assert_eq!(held_tail_start("line\n[SAY] open"), 5);
    }

    #[test]
    fn say_stream_handles_split_markers_and_lines() {
        let mut s = SayStream::new();
        let (v1, s1) = s.push("Checking the file.\n[SA");
        assert_eq!(v1, "Checking the file.\n");
        assert!(s1.is_empty());
        let (v2, s2) = s.push("Y] Running the linter now\n");
        assert_eq!(v2, "");
        assert_eq!(s2, vec![" Running the linter now".to_string()]);
        let (v3, s3) = s.finish();
        assert_eq!(v3, "");
        assert!(s3.is_empty());
    }

    #[test]
    fn sanitizes_single_line_markdown_and_length() {
        assert_eq!(sanitize_say("  Checking **the** `config` file\nnow ").as_deref(), Some("Checking the config file now"));
        assert_eq!(sanitize_say("See [the docs](https://example.com) for details").as_deref(), Some("See the docs https://example.com for details"));
        assert_eq!(sanitize_say("### Heading text").as_deref(), Some("Heading text"));
        let long = format!("Start {}", "z".repeat(400));
        let cut = sanitize_say(&long).unwrap();
        assert_eq!(cut.chars().count(), SAY_MAX_CHARS);
        assert_eq!(sanitize_say("   "), None);
        assert_eq!(sanitize_say("... --- !!! "), None);
    }

    #[test]
    fn rejects_credential_shapes() {
        for bad in [
            "Using sk-abc1234567890",
            "token ghp_abcdef123456",
            "aws AKIAIOSFODNN7EXAMPLE",
            "header Bearer abcdef",
            "https://user:pass@example.com/x",
            "hash 0123456789abcdef0123456789abcdef",
        ] {
            assert_eq!(sanitize_say(bad), None, "must drop: {bad}");
        }
        assert!(sanitize_say("Reading task-list.toml now").is_some());
    }

    #[test]
    fn say_guard_caps_dedupes_and_counts() {
        let mut guard = SayGuard::default();
        assert!(guard.admit("Reading the first file").is_some());
        assert!(guard.admit("Reading the first file").is_none());
        assert_eq!(guard.stats().dropped_duplicate, 1);
        assert!(guard.admit("Reading the first file.").is_none());
        assert!(guard.admit("Calling the second tool").is_some());
        assert!(guard.admit("Opening the third panel").is_some());
        assert!(guard.admit("Checking the fourth thing").is_none());
        assert_eq!(guard.stats().emitted, 3);
        assert_eq!(guard.stats().dropped_limit, 1);
        assert!(guard.admit("").is_none());
        assert_eq!(guard.stats().dropped_invalid, 1);
    }

    #[test]
    fn invite_allowed_dedupes_turn_and_session_caps() {
        reset_invites_for_tests();
        let mut turn = 0usize;
        assert!(invite_allowed("sess-a", "tool:mcp__x__y", &mut turn));
        assert!(!invite_allowed("sess-a", "tool:mcp__x__y", &mut turn));
        assert!(invite_allowed("sess-a", "tool:other", &mut turn));
        assert_eq!(turn, 2);
        assert!(!invite_allowed("sess-a", "tool:third", &mut turn));
        // New turn: per-turn counter reset, per-session dedup still holds.
        let mut next_turn = 0usize;
        assert!(!invite_allowed("sess-a", "tool:mcp__x__y", &mut next_turn));
        for i in 0..8 {
            // The per-turn cap is 2, so each batch of two is its own turn.
            next_turn = 0;
            assert!(invite_allowed("sess-a", &format!("tool:k{i}"), &mut next_turn));
        }
        let mut last_turn = 0usize;
        assert!(!invite_allowed("sess-a", "tool:overflow", &mut last_turn));
        // Another session has its own budget.
        let mut other_turn = 0usize;
        assert!(invite_allowed("sess-b", "tool:mcp__x__y", &mut other_turn));
        reset_invites_for_tests();
    }

    #[test]
    fn builtin_tool_detection() {
        assert!(is_builtin_tool("read_file"));
        assert!(is_builtin_tool("run_shell"));
        assert!(!is_builtin_tool("mcp__github__search"));
        assert!(!is_builtin_tool("self_evolved_tool"));
        assert!(is_mcp_tool("mcp__github__search"));
        assert!(!is_mcp_tool("read_file"));
    }

    #[test]
    fn invitation_text_names_the_tool_or_event() {
        let t = tool_invitation("mcp__docs__search");
        assert!(t.starts_with("[narration] This tool (\"mcp__docs__search\") is not in the built-in activity table."));
        assert!(t.contains("[SAY]"));
        assert!(t.trim_end().ends_with("Never invent actions you did not take."));
        let e = event_invitation("future_event");
        assert!(e.starts_with("[narration] Event \"future_event\" has no UI mapping."));
        assert!(e.contains("[SAY]"));
    }
}
