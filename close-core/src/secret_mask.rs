//! v5.3.1 (T08): the secret mask — credentials are hidden ON SCREEN.
//!
//! WHAT IT DOES
//!
//! A user pastes an API key into the composer, or a tool result prints one.
//! The transcript is local, but the SCREEN is not: a shoulder surfer, a
//! screen share or a screenshot would capture the key. This module finds the
//! credential shapes in a text and produces a DISPLAY copy with the secret
//! covered.
//!
//! THE THREE INVARIANTS
//!
//! I1  The mask is a DISPLAY copy. The text the model receives and the text
//!     the user copies are the original; only the drawing changes.
//! I2  The mask is conservative. A pattern needs a word boundary and a
//!     minimum length before it is treated as a credential, so "task-3" and
//!     "token_count = 200000" are not credentials.
//! I3  The mask never removes a character count. The masked text has exactly
//!     the same length as the original, so a diff of two transcripts still
//!     lines up and the user can see that something was hidden.
//!
//! The rule table is the single source of truth. The web layer carries the
//! same table (see close-gui/web/local_ux.js) and a test compares the two, so
//! the GUI and the TUI never disagree about what a credential is.

use serde::Serialize;

/// How many leading characters stay readable by default.
pub const DEFAULT_VISIBLE_PREFIX: usize = 8;

/// One credential found in a text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MaskedSpan {
    /// Byte offset of the first hidden character.
    pub start: usize,
    /// Byte offset just past the last hidden character.
    pub end: usize,
    /// How many leading characters of the span stay readable.
    pub visible: usize,
    /// What kind of credential it is ("openai", "pem", ...).
    pub kind: &'static str,
}

/// One credential shape.
#[derive(Debug, Clone, Copy)]
pub struct Format {
    /// The name reported in [MaskedSpan::kind].
    pub kind: &'static str,
    /// The prefix that starts the credential.
    pub prefix: &'static str,
    /// Minimum length of the WHOLE credential (prefix included).
    pub min_len: usize,
}

/// The prefixed credential shapes.
///
/// The minimum length is what keeps a word that merely starts like a
/// credential out of the mask.
pub const FORMATS: &[Format] = &[
    Format { kind: "openai", prefix: "sk-", min_len: 12 },
    Format { kind: "openai_live", prefix: "sk_live_", min_len: 24 },
    Format { kind: "openai_test", prefix: "sk_test_", min_len: 24 },
    Format { kind: "stripe_live", prefix: "rk_live_", min_len: 24 },
    Format { kind: "google", prefix: "AIza", min_len: 30 },
    Format { kind: "github", prefix: "ghp_", min_len: 30 },
    Format { kind: "github_oauth", prefix: "gho_", min_len: 30 },
    Format { kind: "github_user", prefix: "ghu_", min_len: 30 },
    Format { kind: "github_server", prefix: "ghs_", min_len: 30 },
    Format { kind: "github_refresh", prefix: "ghr_", min_len: 30 },
    Format { kind: "github_pat", prefix: "github_pat_", min_len: 40 },
    Format { kind: "gitlab", prefix: "glpat-", min_len: 20 },
    Format { kind: "npm", prefix: "npm_", min_len: 20 },
    Format { kind: "huggingface", prefix: "hf_", min_len: 20 },
    Format { kind: "aws_access", prefix: "AKIA", min_len: 16 },
    Format { kind: "aws_temp", prefix: "ASIA", min_len: 16 },
    Format { kind: "alibaba", prefix: "LTAI", min_len: 20 },
    Format { kind: "alicloud", prefix: "AKID", min_len: 20 },
    Format { kind: "slack", prefix: "xoxb-", min_len: 20 },
    Format { kind: "slack_app", prefix: "xapp-", min_len: 40 },
    Format { kind: "shopify", prefix: "shpat_", min_len: 20 },
    Format { kind: "figma", prefix: "figd_", min_len: 20 },
    Format { kind: "sendgrid", prefix: "SG.", min_len: 24 },
    Format { kind: "digitalocean", prefix: "dop_v1_", min_len: 30 },
    Format { kind: "jwt", prefix: "eyJ", min_len: 24 },
];

/// The identifier fragments that make an assignment a credential.
const SECRET_NAME_PARTS: &[&str] = &[
    "apikey", "api_key", "secret", "token", "password", "passwd", "credential",
];

/// Identifier fragments that mean the value is a COUNT, not a secret.
const COUNT_NAME_PARTS: &[&str] = &[
    "count", "max", "min", "budget", "limit", "usage", "length", "size", "num",
    "total",
];

/// Values that are placeholders, not credentials.
const PLACEHOLDER_VALUES: &[&str] = &[
    "your_api_key", "your-api-key", "yourapikey", "changeme", "placeholder",
    "example", "redacted", "xxxxxxxx", "your_token", "your-token",
];

/// Characters a credential may be built from.
fn is_secret_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-_./+=~:".contains(c)
}

/// Characters an identifier (the name before the equals sign) may use.
fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_-.".contains(c)
}

/// Is the character before an occurrence a word character?
///
/// A credential starts a WORD: "task-abc" must not match the "sk-" rule, and
/// "x-sk-abc" may.
fn at_word_boundary(text: &str, start: usize) -> bool {
    if start == 0 {
        return true;
    }
    let prev = text[..start].chars().next_back().unwrap_or(' ');
    !(prev.is_ascii_alphanumeric() || prev == '_')
}

/// The run of credential characters that starts at start.
fn secret_run(text: &str, start: usize) -> usize {
    let mut end = start;
    for (offset, c) in text[start..].char_indices() {
        if !is_secret_char(c) {
            break;
        }
        end = start + offset + c.len_utf8();
    }
    // A trailing dot or dash is punctuation of the sentence, not of the key.
    while end > start {
        let last = text[..end].chars().next_back().unwrap_or(' ');
        if last == '.' || last == '-' || last == '_' || last == ':' || last == '+' || last == '=' {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    end
}

/// Add a span, merging it into the one before it when they overlap.
fn push_span(spans: &mut Vec<MaskedSpan>, start: usize, end: usize, kind: &'static str) {
    if end <= start {
        return;
    }
    if let Some(last) = spans.last_mut() {
        if start < last.end {
            if end > last.end {
                last.end = end;
            }
            return;
        }
    }
    spans.push(MaskedSpan {
        start,
        end,
        visible: 0,
        kind,
    });
}

/// The PEM private key blocks in a text.
fn scan_pem(text: &str, spans: &mut Vec<MaskedSpan>) {
    const BEGIN: &str = "-----BEGIN";
    const END: &str = "-----END";
    let mut cursor = 0usize;
    while let Some(rel) = text[cursor..].find(BEGIN) {
        let start = cursor + rel;
        let Some(rel_end) = text[start..].find(END) else {
            break;
        };
        // The BODY is the secret; the BEGIN and END lines only name the
        // format, so they stay readable.
        let body_start = text[start..]
            .find('\n')
            .map(|n| start + n + 1)
            .unwrap_or(start + rel_end);
        let body_end = start + rel_end;
        if body_end > body_start {
            push_span(spans, body_start, body_end, "pem");
        }
        // Continue after the END line.
        let tail = &text[body_end..];
        let line_end = tail
            .find('\n')
            .map(|n| body_end + n + 1)
            .unwrap_or(text.len());
        cursor = line_end.max(body_end + 1);
    }
}

/// The password inside a URL.
fn scan_url_password(text: &str, spans: &mut Vec<MaskedSpan>) {
    let mut cursor = 0usize;
    while let Some(rel) = text[cursor..].find("://") {
        let scheme_end = cursor + rel + 3;
        let authority_end = text[scheme_end..]
            .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
            .map(|n| scheme_end + n)
            .unwrap_or(text.len());
        let authority = &text[scheme_end..authority_end];
        if let Some(at) = authority.rfind('@') {
            let userinfo = &authority[..at];
            if let Some(colon) = userinfo.find(':') {
                let pw_start = scheme_end + colon + 1;
                let pw_end = scheme_end + at;
                if pw_end > pw_start {
                    push_span(spans, pw_start, pw_end, "url_password");
                }
            }
        }
        cursor = authority_end.max(scheme_end);
    }
}

/// The token of a "Bearer <token>" header.
fn scan_bearer(text: &str, spans: &mut Vec<MaskedSpan>) {
    let mut cursor = 0usize;
    while let Some(rel) = text[cursor..].find("Bearer ") {
        let start = cursor + rel + "Bearer ".len();
        let end = secret_run(text, start);
        if end - start >= 16 {
            push_span(spans, start, end, "bearer");
        }
        cursor = start;
    }
}

/// The value of a "name = value" or "name: value" assignment.
fn scan_assignments(text: &str, spans: &mut Vec<MaskedSpan>) {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
            i += 1;
            continue;
        }
        let name_start = i;
        while i < bytes.len() && is_name_char(bytes[i] as char) {
            i += 1;
        }
        let name = &text[name_start..i];
        // The name must stand alone: "x-api-key" counts, "monkey" does not.
        let lowered = name.to_ascii_lowercase();
        let is_secret_name = SECRET_NAME_PARTS.iter().any(|part| {
            lowered == *part
                || lowered.ends_with(part)
                || lowered.contains(&format!("_{part}"))
        });
        if !is_secret_name {
            continue;
        }
        if COUNT_NAME_PARTS.iter().any(|part| lowered.contains(part))
            && !lowered.contains("password")
            && !lowered.contains("secret")
        {
            continue;
        }
        // Skip the separator.
        let mut j = i;
        while j < bytes.len()
            && (bytes[j] == b' ' || bytes[j] == b'\t' || bytes[j] == b'"' || bytes[j] == b'\'')
        {
            j += 1;
        }
        if j >= bytes.len() || (bytes[j] != b'=' && bytes[j] != b':') {
            continue;
        }
        j += 1;
        while j < bytes.len()
            && (bytes[j] == b' ' || bytes[j] == b'\t' || bytes[j] == b'"' || bytes[j] == b'\'')
        {
            j += 1;
        }
        let value_start = j;
        let value_end = secret_run(text, value_start);
        let value = &text[value_start..value_end];
        if value.len() < 8 {
            continue;
        }
        let lowered_value = value.to_ascii_lowercase();
        if PLACEHOLDER_VALUES
            .iter()
            .any(|p| lowered_value == *p || lowered_value.starts_with(p))
        {
            continue;
        }
        let all_digits = value.chars().all(|c| c.is_ascii_digit());
        if all_digits && !lowered.contains("password") && !lowered.contains("secret") {
            continue;
        }
        push_span(spans, value_start, value_end, "assignment");
        i = value_end.max(value_start);
    }
}

/// The prefixed credentials in a text.
fn scan_prefixed(text: &str, spans: &mut Vec<MaskedSpan>) {
    for format in FORMATS {
        let mut cursor = 0usize;
        while let Some(rel) = text[cursor..].find(format.prefix) {
            let start = cursor + rel;
            if !at_word_boundary(text, start) {
                cursor = start + format.prefix.len();
                continue;
            }
            let end = secret_run(text, start);
            if end - start >= format.min_len {
                push_span(spans, start, end, format.kind);
                cursor = end;
            } else {
                cursor = start + format.prefix.len();
            }
        }
    }
}

/// Every credential in a text, as byte spans.
pub fn scan(text: &str) -> Vec<MaskedSpan> {
    let mut spans: Vec<MaskedSpan> = Vec::new();
    scan_pem(text, &mut spans);
    scan_url_password(text, &mut spans);
    scan_bearer(text, &mut spans);
    scan_assignments(text, &mut spans);
    scan_prefixed(text, &mut spans);
    spans.sort_by_key(|s| s.start);
    // Merge the overlaps the different rules produced.
    let mut merged: Vec<MaskedSpan> = Vec::with_capacity(spans.len());
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start < last.end => {
                if span.end > last.end {
                    last.end = span.end;
                }
            }
            _ => merged.push(span),
        }
    }
    merged
}

/// The display copy of a text: the credentials are covered, everything else
/// is untouched (I1, I3).
pub fn mask(text: &str) -> String {
    mask_with(text, DEFAULT_VISIBLE_PREFIX)
}

/// The display copy of a text, with a chosen number of readable leading
/// characters per credential.
pub fn mask_with(text: &str, visible: usize) -> String {
    let spans = scan(text);
    if spans.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for span in spans {
        if span.start < last {
            continue;
        }
        out.push_str(&text[last..span.start]);
        let secret = &text[span.start..span.end];
        let len = secret.chars().count();
        let keep = visible.min(len.saturating_sub(1)).min(len / 2);
        out.push_str(&secret.chars().take(keep).collect::<String>());
        for _ in keep..len {
            out.push('*');
        }
        last = span.end;
    }
    out.push_str(&text[last..]);
    out
}

/// The masked copy together with the spans, so a UI can offer a "reveal"
/// control per credential instead of one global switch.
pub fn mask_spans(text: &str, visible: usize) -> (String, Vec<MaskedSpan>) {
    let mut spans = scan(text);
    let masked = mask_with(text, visible);
    for span in spans.iter_mut() {
        let len = text[span.start..span.end].chars().count();
        span.visible = visible.min(len.saturating_sub(1)).min(len / 2);
    }
    (masked, spans)
}

/// True when the text carries something that looks like a credential.
pub fn contains_secret(text: &str) -> bool {
    !scan(text).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_api_key_is_masked_but_its_prefix_stays_readable() {
        let key = "sk-abcdefghijklmnopqrstuvwxyz0123456789";
        let masked = mask(&format!("the key is {key}"));
        assert!(masked.contains("sk-ab"), "the prefix stays readable: {masked}");
        assert!(!masked.contains("abcdefghijklmnop"), "the rest is hidden");
        assert!(masked.contains('*'));
    }

    #[test]
    fn a_word_that_merely_looks_like_a_key_is_not_masked() {
        let text = "task-3 and risk-7 and the ask-42 line";
        assert_eq!(mask(text), text, "no false positive: {text}");
    }

    #[test]
    fn a_token_count_is_not_a_credential() {
        let text = "max_tokens = 200000 and token_count = 12";
        assert_eq!(mask(text), text, "no false positive: {text}");
    }

    #[test]
    fn a_github_token_is_masked() {
        let text = "ghp_1234567890abcdefghijklmnopqrstuvwxyz";
        let masked = mask(text);
        assert!(!masked.contains("1234567890abcdefghij"), "{masked}");
    }

    #[test]
    fn a_pem_private_key_is_masked() {
        let text = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA1234567890\n-----END RSA PRIVATE KEY-----";
        let masked = mask(text);
        assert!(!masked.contains("MIIEowIBAAKCAQEA"), "{masked}");
        assert!(masked.contains("BEGIN RSA PRIVATE KEY"), "the header stays");
    }

    #[test]
    fn a_password_inside_a_url_is_masked() {
        let text = "clone https://user:hunter2pass@example.com/repo.git";
        let masked = mask(text);
        assert!(!masked.contains("hunter2pass"), "{masked}");
        assert!(masked.contains("https://user:"), "the rest of the URL stays");
    }

    #[test]
    fn a_named_api_key_is_masked() {
        let text = "api_key = \"abcdef0123456789abcdef\"";
        let masked = mask(text);
        assert!(!masked.contains("abcdef0123456789"), "{masked}");
    }

    #[test]
    fn a_placeholder_is_not_masked() {
        let text = "api_key = your_api_key_here";
        assert_eq!(mask(text), text);
    }

    #[test]
    fn a_bearer_header_is_masked() {
        let text = "Authorization: Bearer abcdefghijklmnopqrstuvwxyz012345";
        let masked = mask(text);
        assert!(!masked.contains("abcdefghijklmnop"), "{masked}");
    }

    #[test]
    fn the_masked_text_has_the_same_length_as_the_original() {
        let text = "key sk-abcdefghijklmnopqrstuvwxyz0123456789 end";
        assert_eq!(mask(text).chars().count(), text.chars().count());
    }

    #[test]
    fn a_text_without_a_credential_is_untouched() {
        let text = "the build is green and the tests pass";
        assert_eq!(mask(text), text);
        assert!(!contains_secret(text));
    }

    #[test]
    fn the_spans_point_at_the_credential() {
        let text = "the key is sk-abcdefghijklmnopqrstuvwxyz0123456789";
        let spans = scan(text);
        assert_eq!(spans.len(), 1);
        assert_eq!(
            &text[spans[0].start..spans[0].end],
            "sk-abcdefghijklmnopqrstuvwxyz0123456789"
        );
    }

    #[test]
    fn a_short_credential_is_left_alone() {
        // "sk-abc" is too short to be a key: masking it would hide ordinary
        // words that begin the same way.
        let text = "sk-abc";
        assert_eq!(mask(text), text);
    }
}
