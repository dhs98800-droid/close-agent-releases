//! Reading the fields out of a status line.
//!
//! The worker reports its state as one human-readable line:
//!
//! `Ready · model=deepseek-chat · provider=work · tools=102`
//!
//! and the TUI reads the model and the provider back out of it. The old
//! reader stopped at the first space or middot, so a model whose display
//! name contains a space -- `llama 3 8b`, `DeepSeek Flash 1214` -- was
//! shown as `llama` and `DeepSeek`. The name was cut in half on screen.
//!
//! The line is a sequence of fields separated by a middot, and a field is a
//! key, an equals sign and a value. The value may contain spaces: only the
//! middot ends it.

/// The separator between two fields on a status line.
const FIELD_SEP: &str = " \u{00b7}";

/// The value of `key=` in a status line, if the line carries it.
///
/// The value runs from the equals sign to the next field separator, so a
/// value with spaces in it survives intact.
pub fn field<'a>(status: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    for part in status.split(FIELD_SEP) {
        let part = part.trim_start();
        if let Some(rest) = part.strip_prefix(prefix.as_str()) {
            let value = rest.trim_end();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

/// The integer value of `key=` in a status line.
///
/// A field that is not a number is not a number: the reader used to take
/// whatever digits it could find, which turned "tools=unknown" into 0 and
/// made a broken report look like an idle one.
pub fn number(status: &str, key: &str) -> Option<u64> {
    field(status, key).and_then(|v| v.trim().parse::<u64>().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_is_read_whole() {
        let status = "Ready · model=deepseek-chat · provider=work · tools=102";
        assert_eq!(field(status, "model"), Some("deepseek-chat"));
        assert_eq!(field(status, "provider"), Some("work"));
        assert_eq!(number(status, "tools"), Some(102));
    }

    /// The bug the audit reported: a display name with a space in it was cut
    /// at the first space.
    #[test]
    fn a_name_with_spaces_survives() {
        let status = "Ready · model=llama 3 8b · provider=local · tools=12";
        assert_eq!(field(status, "model"), Some("llama 3 8b"));
        assert_eq!(field(status, "provider"), Some("local"));

        let switched =
            "Model switched to 'beta' · model=DeepSeek Flash 1214 · provider=beta · window=250000";
        assert_eq!(field(switched, "model"), Some("DeepSeek Flash 1214"));
        assert_eq!(field(switched, "provider"), Some("beta"));
        assert_eq!(field(switched, "window"), Some("250000"));
    }

    #[test]
    fn a_missing_field_is_none() {
        let status = "Ready · model=deepseek-chat · provider=work · tools=102";
        assert_eq!(field(status, "context"), None);
        assert_eq!(field(status, "window"), None);
    }

    #[test]
    fn a_field_is_not_read_from_the_wrong_place() {
        // The provider id must not be picked out of the model name.
        let status = "Ready · model=provider-of-things · provider=work · tools=1";
        assert_eq!(field(status, "model"), Some("provider-of-things"));
        assert_eq!(field(status, "provider"), Some("work"));
    }

    #[test]
    fn a_number_that_is_not_a_number_is_none() {
        assert_eq!(number("Ready · tools=unknown", "tools"), None);
        assert_eq!(number("Ready · tools=", "tools"), None);
    }
}
