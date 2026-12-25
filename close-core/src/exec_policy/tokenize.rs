use super::*;

/// Push the word being built, if any, and reset the accumulator.
pub(super) fn flush_word(
    word: &mut String,
    in_word: &mut bool,
    quoted: &mut bool,
    tokens: &mut Vec<Token>,
) {
    if *in_word {
        tokens.push(Token::Word(std::mem::take(word)));
        *in_word = false;
        *quoted = false;
    }
}

/// Push a separator, collapsing a run of them ("\r\n", ";;", "& ;").
pub(super) fn flush_sep(tokens: &mut Vec<Token>, op: Op) {
    if op == Op::Semi && matches!(tokens.last(), Some(Token::Op(Op::Semi))) {
        return;
    }
    tokens.push(Token::Op(op));
}

/// Consume the balanced tail of a bracket construct, returning its raw text.
///
/// Quotes and backslashes are kept VERBATIM: the result is handed back to the
/// tokenizer, so the inner command must re-tokenize exactly as the shell would
/// read it. None means the construct was never closed.
pub(super) fn scan_balanced(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    open: char,
    close: char,
) -> Option<String> {
    let mut depth = 1usize;
    let mut inner = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                inner.push('\\');
                if let Some(next) = chars.next() {
                    inner.push(next);
                }
            }
            '\'' => {
                inner.push('\'');
                while let Some(x) = chars.next() {
                    inner.push(x);
                    if x == '\'' {
                        break;
                    }
                }
            }
            '"' => {
                inner.push('"');
                while let Some(x) = chars.next() {
                    if x == '\\' {
                        inner.push('\\');
                        if let Some(y) = chars.next() {
                            inner.push(y);
                        }
                        continue;
                    }
                    inner.push(x);
                    if x == '"' {
                        break;
                    }
                }
            }
            c if c == open => {
                depth += 1;
                inner.push(c);
            }
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(inner);
                }
                inner.push(c);
            }
            c => inner.push(c),
        }
    }
    None
}

/// Consume an arithmetic expansion `$(( … ))`, returning its raw text.
///
/// It is NOT a command: it expands to a number, so nothing is decided about it.
/// None means the construct was never closed.
pub(super) fn scan_arith(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    let mut depth = 1usize;
    let mut inner = String::new();
    while let Some(c) = chars.next() {
        match c {
            '(' => {
                depth += 1;
                inner.push(c);
            }
            ')' => {
                depth -= 1;
                if depth == 0 {
                    // `$((` opened two parens, so it closes with two.
                    return if chars.peek() == Some(&')') {
                        chars.next();
                        Some(inner)
                    } else {
                        None
                    };
                }
                inner.push(c);
            }
            c => inner.push(c),
        }
    }
    None
}

/// Consume a backtick substitution, returning the raw command inside it.
pub(super) fn scan_tick(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    let mut inner = String::new();
    while let Some(c) = chars.next() {
        if c == '\\' {
            inner.push('\\');
            if let Some(next) = chars.next() {
                inner.push(next);
            }
            continue;
        }
        if c == TICK {
            return Some(inner);
        }
        inner.push(c);
    }
    None
}

/// Read one command substitution and record the command it would run.
///
/// `paren` says the construct opened with `$(` (already consumed) rather than a
/// backtick. On success the substitution is appended to `word` exactly as
/// written, so the outer segment still displays what the user typed, and the
/// inner command text goes to `nested` under the segment it belongs to.
pub(super) fn substitution(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    word: &mut String,
    nested: &mut Vec<(usize, String)>,
    slot: usize,
    paren: bool,
) -> Result<(), PolicyError> {
    if paren {
        if chars.peek() == Some(&'(') {
            chars.next();
            word.push_str("$((");
            let inner =
                scan_arith(chars).ok_or(PolicyError::UnclosedSubstitution { what: "$((" })?;
            word.push_str(&inner);
            word.push_str("))");
            return Ok(());
        }
        let inner = scan_balanced(chars, '(', ')')
            .ok_or(PolicyError::UnclosedSubstitution { what: "$(" })?;
        word.push_str("$(");
        word.push_str(&inner);
        word.push(')');
        nested.push((slot, inner));
    } else {
        let inner = scan_tick(chars).ok_or(PolicyError::UnclosedSubstitution { what: "\u{60}" })?;
        word.push(TICK);
        word.push_str(&inner);
        word.push(TICK);
        nested.push((slot, inner));
    }
    Ok(())
}

/// Does this command contain a `$(…)`, `$((…))` or backtick substitution?
///
/// v3.0.6 P0-1: the whole-command prefix table (crate::permission_rules) matches
/// a prefix of the TEXT, so a substitution hides a second command from it. A
/// prefix match on such a line is not evidence about what will run, and the gate
/// must not treat it as one.
pub fn has_command_substitution(command: &str) -> bool {
    let mut chars = command.chars().peekable();
    let mut in_single = false;
    while let Some(c) = chars.next() {
        match c {
            '\'' => in_single = !in_single,
            // v3.1.2 (P2-21): a backslash is an escape ONLY outside single
            // quotes; inside '...' it is a literal character. Escaping the
            // closing quote there made `echo 'a\'$(rm -rf /)` look like one
            // quoted string and hid the `$()` from this scan.
            '\\' if !in_single => {
                chars.next();
            }
            '$' if !in_single && chars.peek() == Some(&'(') => return true,
            // v3.1.1 (P0-2): process substitution also runs a hidden command.
            '>' | '<' | '=' if !in_single && chars.peek() == Some(&'(') => return true,
            TICK if !in_single => return true,
            _ => {}
        }
    }
    false
}

/// Split a command into words and operators, honouring quoting and escapes.
///
/// Quotes are removed from the emitted words but protect their contents: a ';'
/// inside "a;b" never becomes a separator. A backslash escapes the next
/// character outside quotes and, inside double quotes, only the characters a
/// POSIX shell unescapes; every other backslash is kept as written.
pub(super) fn tokenize(command: &str) -> Result<(Vec<Token>, Vec<(usize, String)>), PolicyError> {
    let mut tokens: Vec<Token> = Vec::new();
    // v3.0.6 (P0-1): the commands hidden inside `$(…)` and backticks, each with
    // the index of the simple command it belongs to. They are NOT part of this
    // token stream -- they are separate commands that run in a subshell -- so
    // they are decided separately and folded into the same verdict.
    let mut nested: Vec<(usize, String)> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quoted = false;
    let mut chars = command.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                quoted = true;
                let mut closed = false;
                for inner in chars.by_ref() {
                    if inner == '\'' {
                        closed = true;
                        break;
                    }
                    word.push(inner);
                }
                if !closed {
                    return Err(PolicyError::UnterminatedQuote { quote: '\'' });
                }
            }
            '"' => {
                in_word = true;
                quoted = true;
                let mut closed = false;
                while let Some(inner) = chars.next() {
                    match inner {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => match chars.next() {
                            Some(escaped)
                                if escaped == '"'
                                    || escaped == '\\'
                                    || escaped == '$'
                                    || escaped == TICK =>
                            {
                                word.push(escaped)
                            }
                            Some(other) => {
                                word.push('\\');
                                word.push(other);
                            }
                            None => word.push('\\'),
                        },
                        // v3.0.6 (P0-1): a substitution runs a command even when
                        // it sits inside double quotes, so it is read here too.
                        // Its text stays in the word, for display; the command
                        // it would run is decided on its own.
                        '$' if chars.peek() == Some(&'(') => {
                            chars.next();
                            let slot = separator_count(&tokens);
                            substitution(&mut chars, &mut word, &mut nested, slot, true)?;
                        }
                        TICK => {
                            let slot = separator_count(&tokens);
                            substitution(&mut chars, &mut word, &mut nested, slot, false)?;
                        }
                        other => word.push(other),
                    }
                }
                if !closed {
                    return Err(PolicyError::UnterminatedQuote { quote: '"' });
                }
            }
            '\\' => {
                in_word = true;
                match chars.next() {
                    Some(escaped) => word.push(escaped),
                    None => word.push('\\'),
                }
            }
            c if c.is_whitespace() => {
                flush_word(&mut word, &mut in_word, &mut quoted, &mut tokens);
                if c == '\n' {
                    flush_sep(&mut tokens, Op::Semi);
                }
            }
            '#' if !in_word => {
                // A comment runs to the end of the line; the newline itself is
                // left for the whitespace arm so the command still terminates.
                while let Some(&next) = chars.peek() {
                    if next == '\n' {
                        break;
                    }
                    chars.next();
                }
            }
            '&' => {
                flush_word(&mut word, &mut in_word, &mut quoted, &mut tokens);
                if chars.peek() == Some(&'&') {
                    chars.next();
                    flush_sep(&mut tokens, Op::And);
                } else {
                    // A single '&' backgrounds the command: still a boundary.
                    flush_sep(&mut tokens, Op::Semi);
                }
            }
            '|' => {
                flush_word(&mut word, &mut in_word, &mut quoted, &mut tokens);
                if chars.peek() == Some(&'|') {
                    chars.next();
                    flush_sep(&mut tokens, Op::Or);
                } else {
                    flush_sep(&mut tokens, Op::Pipe);
                }
            }
            ';' => {
                flush_word(&mut word, &mut in_word, &mut quoted, &mut tokens);
                flush_sep(&mut tokens, Op::Semi);
            }
            '>' => {
                // v3.1.1 (P0-2): `>(…)` is a PROCESS SUBSTITUTION in bash/zsh, not
                // an output redirect. The command inside runs before the outer
                // one, so read it as a nested command just like `$(…)`;
                // otherwise `cargo test >(rm -rf x)` matched an allow prefix.
                if chars.peek() == Some(&'(') {
                    chars.next();
                    flush_word(&mut word, &mut in_word, &mut quoted, &mut tokens);
                    in_word = true;
                    let slot = separator_count(&tokens);
                    let inner = scan_balanced(&mut chars, '(', ')')
                        .ok_or(PolicyError::UnclosedSubstitution { what: ">(" })?;
                    word.push_str(">(");
                    word.push_str(&inner);
                    word.push(')');
                    nested.push((slot, inner));
                    continue;
                }
                // "2>" -- a bare fd number belongs to the operator, not to argv.
                let fd_only =
                    !word.is_empty() && !quoted && word.chars().all(|ch| ch.is_ascii_digit());
                if fd_only {
                    word.clear();
                    in_word = false;
                } else {
                    flush_word(&mut word, &mut in_word, &mut quoted, &mut tokens);
                }
                if chars.peek() == Some(&'>') {
                    chars.next();
                    flush_sep(&mut tokens, Op::Append);
                } else {
                    flush_sep(&mut tokens, Op::Out);
                }
                // "2>&1" duplicates an fd; record it as a target and keep the
                // digits out of the arguments.
                if chars.peek() == Some(&'&') {
                    chars.next();
                    let mut target = String::from("&");
                    while let Some(&next) = chars.peek() {
                        if next.is_ascii_digit() || next == '-' {
                            target.push(next);
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    tokens.push(Token::Word(target));
                }
            }
            '<' => {
                // v3.1.1 (P0-2): `<(…)` is the input form of process substitution.
                if chars.peek() == Some(&'(') {
                    chars.next();
                    flush_word(&mut word, &mut in_word, &mut quoted, &mut tokens);
                    in_word = true;
                    let slot = separator_count(&tokens);
                    let inner = scan_balanced(&mut chars, '(', ')')
                        .ok_or(PolicyError::UnclosedSubstitution { what: "<(" })?;
                    word.push_str("<(");
                    word.push_str(&inner);
                    word.push(')');
                    nested.push((slot, inner));
                    continue;
                }
                flush_word(&mut word, &mut in_word, &mut quoted, &mut tokens);
                if chars.peek() == Some(&'<') {
                    chars.next();
                }
                flush_sep(&mut tokens, Op::In);
            }
            // v3.0.6 (P0-1): `$(…)` and backticks are command substitutions, not
            // ordinary characters. They used to be swallowed into the current
            // word, so `cargo test $(rm -rf x)` looked like one plain
            // `cargo test` command and an allow rule matched it.
            // v3.1.1 (P0-2 sibling): zsh's `=(…)` process substitution also
            // runs the command inside before the outer command.
            '=' if chars.peek() == Some(&'(') => {
                chars.next();
                flush_word(&mut word, &mut in_word, &mut quoted, &mut tokens);
                in_word = true;
                let slot = separator_count(&tokens);
                let inner = scan_balanced(&mut chars, '(', ')')
                    .ok_or(PolicyError::UnclosedSubstitution { what: "=(" })?;
                word.push_str("=(");
                word.push_str(&inner);
                word.push(')');
                nested.push((slot, inner));
            }
            '$' if chars.peek() == Some(&'(') => {
                chars.next();
                in_word = true;
                let slot = separator_count(&tokens);
                substitution(&mut chars, &mut word, &mut nested, slot, true)?;
            }
            TICK => {
                in_word = true;
                let slot = separator_count(&tokens);
                substitution(&mut chars, &mut word, &mut nested, slot, false)?;
            }
            other => {
                in_word = true;
                word.push(other);
            }
        }
    }
    flush_word(&mut word, &mut in_word, &mut quoted, &mut tokens);
    Ok((tokens, nested))
}

/// How many simple commands the token stream has already closed.
///
/// A substitution belongs to the command being built right now, so this is its
/// index among the segments `decide` will produce. Redirect operators are not
/// separators and are not counted.
pub(super) fn separator_count(tokens: &[Token]) -> usize {
    tokens
        .iter()
        .filter(|token| {
            matches!(
                token,
                Token::Op(Op::And) | Token::Op(Op::Or) | Token::Op(Op::Pipe) | Token::Op(Op::Semi)
            )
        })
        .count()
}

/// Cut the token stream into simple commands at separator operators.
///
/// A redirect operator binds to the word after it rather than ending a command,
/// which is why this walks with lookahead instead of splitting blindly.
pub(super) fn group(tokens: &[Token]) -> Result<Vec<Slot>, PolicyError> {
    let mut slots: Vec<Slot> = Vec::new();
    let mut current = Slot::default();
    let mut last_sep = Op::Semi;
    let mut index = 0;

    while index < tokens.len() {
        match &tokens[index] {
            Token::Word(word) => {
                current.words.push(word.clone());
                index += 1;
            }
            Token::Op(Op::Out) | Token::Op(Op::Append) => {
                let append = matches!(&tokens[index], Token::Op(Op::Append));
                match tokens.get(index + 1) {
                    Some(Token::Word(target)) => {
                        // v3.1.2 (P2-22): `2>&1` duplicates a file descriptor;
                        // it is NOT a file redirect. Recording target "&1" made
                        // every read-only command with `2>&1` look like it wrote
                        // a file (Mutating / sent for approval).
                        let fd_dup = target.len() >= 2
                            && target.starts_with('&')
                            && target[1..].chars().all(|c| c.is_ascii_digit() || c == '-');
                        if !fd_dup {
                            current.redirects.push(Redirection {
                                target: target.clone(),
                                append,
                            });
                        }
                        index += 2;
                    }
                    _ => return Err(PolicyError::DanglingRedirect),
                }
            }
            Token::Op(Op::In) => match tokens.get(index + 1) {
                Some(Token::Word(_)) => index += 2,
                _ => return Err(PolicyError::DanglingRedirect),
            },
            Token::Op(op) => {
                last_sep = *op;
                slots.push(std::mem::take(&mut current));
                index += 1;
            }
        }
    }
    slots.push(current);

    let is_empty = |slot: &Slot| slot.words.is_empty() && slot.redirects.is_empty();
    if slots.last().is_some_and(is_empty) {
        // A trailing ';' is legal and adds nothing; a trailing '|' is not.
        if last_sep == Op::Semi {
            slots.pop();
        } else {
            return Err(PolicyError::DanglingOperator {
                sep: match last_sep {
                    Op::And => "&&",
                    Op::Or => "||",
                    Op::Pipe => "|",
                    _ => ";",
                },
            });
        }
    }
    if slots.iter().all(is_empty) {
        // A command made of nothing but separators (";") runs nothing.
        return Ok(Vec::new());
    }
    if slots.iter().any(is_empty) {
        return Err(PolicyError::EmptySegment);
    }
    Ok(slots)
}

/// Options of a wrapper that consume the following word as their value.
///
/// Only options that take a separate value are listed: a bare flag such as
/// sudo -E or nice -5 consumes nothing, so the next word is still the program.
pub(super) fn wrapper_value_flags(wrapper: &str) -> &'static [&'static str] {
    match wrapper {
        "sudo" | "doas" => &[
            "-u", "-g", "-p", "-U", "-G", "-C", "-h", "-r", "-t", "-D", "-R",
        ],
        "env" => &["-u", "-C", "-S", "--unset", "--chdir", "--split-string"],
        "nice" => &["-n", "--adjustment"],
        "time" => &["-f", "-o", "--format", "--output"],
        "stdbuf" => &["-i", "-o", "-e"],
        "exec" => &["-a"],
        _ => &[],
    }
}

/// Is this word a leading NAME=VALUE assignment (and not an argument such as
/// "-Dkey=value", whose first character is not a name character)?
pub(super) fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// Skip a wrapper's own options, leaving the program at the front.
pub(super) fn skip_wrapper_flags(words: &mut Vec<String>, wrapper: &str) {
    let value_flags = wrapper_value_flags(wrapper);
    loop {
        let Some(first) = words.first() else {
            return;
        };
        if first == "--" {
            words.remove(0);
            return;
        }
        if !first.starts_with('-') || first == "-" {
            return;
        }
        let takes_value = value_flags.contains(&first.as_str());
        words.remove(0);
        if takes_value && words.first().is_some_and(|next| !next.starts_with('-')) {
            words.remove(0);
        }
    }
}

/// Peel env assignments and wrappers until the real program is in front.
pub(super) fn strip_wrappers(
    words: &mut Vec<String>,
    env: &mut Vec<String>,
    wrappers: &mut Vec<String>,
) {
    loop {
        while words.first().is_some_and(|word| is_assignment(word)) {
            let assignment = words.remove(0);
            env.push(assignment);
        }
        let Some(first) = words.first() else {
            return;
        };
        let wrapper = basename(first).to_string();
        if !WRAPPERS.contains(&wrapper.as_str()) {
            return;
        }
        wrappers.push(wrapper.clone());
        words.remove(0);
        skip_wrapper_flags(words, &wrapper);
    }
}
