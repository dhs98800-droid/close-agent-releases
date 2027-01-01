//! Copy text out of the terminal.
//!
//! v5.3.1: the desktop app copies a selection with the browser clipboard API.
//! A terminal has no such API. The standard way to ask a terminal emulator to
//! put text on the system clipboard is OSC 52 ("set clipboard"), which every
//! mainstream emulator (and every SSH client that forwards it) understands.
//!
//! The sequence is built by a pure function so the exact bytes can be tested
//! without a terminal.

use base64::Engine;

/// The longest text OSC 52 carries in one go.
///
/// xterm refuses sequences above ~74 KB and many emulators have their own
/// (smaller) limit; a terminal that refuses the whole sequence copies nothing,
/// so the text is cut and the caller says so.
pub const MAX_COPY_BYTES: usize = 60_000;

/// The OSC 52 escape sequence that asks the terminal to copy `text`.
///
/// The payload is base64 (the OSC 52 contract) and the sequence is terminated
/// by BEL, the form every emulator accepts.
pub fn osc52_sequence(text: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    format!("\u{1b}]52;c;{encoded}\u{7}")
}

/// Copy `text` to the system clipboard through the terminal.
///
/// Returns the number of bytes that were actually offered: a text longer than
/// [`MAX_COPY_BYTES`] is cut, and the caller tells the user it was cut rather
/// than pretending the whole thing was copied.
pub fn copy_to_clipboard(text: &str) -> std::io::Result<usize> {
    use std::io::Write;
    let (payload, cut) = cut_for_clipboard(text);
    let mut out = std::io::stdout();
    out.write_all(osc52_sequence(payload).as_bytes())?;
    out.flush()?;
    Ok(if cut { MAX_COPY_BYTES } else { payload.len() })
}

/// The text that actually goes to the clipboard, and whether it was cut.
///
/// A terminal that refuses an oversized sequence copies NOTHING, so a long
/// answer is cut instead of lost — and on a character boundary, because half
/// a UTF-8 sequence would end the clipboard with a replacement character.
pub fn cut_for_clipboard(text: &str) -> (&str, bool) {
    if text.len() <= MAX_COPY_BYTES {
        return (text, false);
    }
    let mut end = MAX_COPY_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sequence_is_osc52_with_base64_payload() {
        let seq = osc52_sequence("hello");
        assert!(seq.starts_with("\u{1b}]52;c;"), "{seq:?}");
        assert!(seq.ends_with('\u{7}'), "{seq:?}");
        let payload = seq
            .trim_start_matches("\u{1b}]52;c;")
            .trim_end_matches('\u{7}');
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .expect("payload is base64");
        assert_eq!(String::from_utf8(decoded).unwrap(), "hello");
    }

    /// The payload must be one line: a newline inside the base64 body is
    /// still valid base64, but a raw newline in the escape sequence would
    /// terminate it early on some emulators.
    #[test]
    fn the_payload_has_no_raw_newline() {
        let seq = osc52_sequence("one\ntwo");
        assert!(!seq.trim_end_matches('\u{7}').contains('\n'), "{seq:?}");
    }

    #[test]
    fn a_huge_text_is_cut_on_a_character_boundary() {
        let long = "a".repeat(MAX_COPY_BYTES + 10);
        let (payload, cut) = cut_for_clipboard(&long);
        assert!(cut, "a long text must be cut, not refused");
        assert_eq!(payload.len(), MAX_COPY_BYTES);
    }

    /// A multi-byte character at the cut point must not be split.
    #[test]
    fn a_cut_never_splits_a_character() {
        let mut long = "a".repeat(MAX_COPY_BYTES - 1);
        long.push('\u{20ac}'); // three bytes (euro sign)
        let (payload, cut) = cut_for_clipboard(&long);
        assert!(cut);
        assert!(payload.ends_with('a'), "a half character reached the clipboard");
        assert_eq!(payload.len(), MAX_COPY_BYTES - 1);
    }
}
