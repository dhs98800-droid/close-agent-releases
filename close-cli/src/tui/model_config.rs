//! The model sheet, as a command line.
//!
//! v5.3.1: the desktop app edits a model in a form. A terminal form is a
//! command with arguments, and the two write the same file through the same
//! helpers, so neither front end can drift from the other.
//!
//! This module holds the wording the terminal shows; the writes live in
//! `crate::parity`, next to the other config writers.

/// The usage block `/models` prints with the profile list.
pub const HELP: &str = concat!(
    "  /models list                             show every configured profile\n",
    "  /models add <name> <base_url> <api_key> <model> [window]\n",
    "  /models set <name> <field> <value>       field: model, base_url, api_key, vendor,\n",
    "                                            context_window, effort, reasoning,\n",
    "                                            thinking_wire, wire_api\n",
    "  /models use <name>                      switch to a profile and remember it\n",
    "  /models remove <name>                   delete a profile",
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_help_names_every_subcommand() {
        for word in ["list", "add", "set", "use", "remove"] {
            assert!(HELP.contains(word), "help must mention '{word}':\n{HELP}");
        }
    }

    #[test]
    fn the_help_is_english_and_ascii() {
        assert!(HELP.is_ascii(), "the terminal help must be ASCII");
    }
}
