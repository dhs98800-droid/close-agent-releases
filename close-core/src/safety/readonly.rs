use super::*;

/// A read-only-looking shell command. Deliberately narrow.
///
/// v3.0.6 (P1): this used to be a substring scan over the whole lowercased line
/// -- "the first word is on the reader list" plus "no mutator appears anywhere".
/// Reading only the FIRST word left the rest of the line unexamined, so
/// `cat${IFS}/etc/shadow` contained neither "cat " nor a mutator and counted as
/// a read, and a command substitution could carry a second program past the
/// scan entirely.
///
/// It now parses the line with crate::exec_policy -- the same parser the
/// approval layer uses -- and calls a command read-only only when EVERY simple
/// command in it runs a reader from the table below, with no stdout
/// redirection. Anything the parser cannot model is NOT cheap: it goes to the
/// judgment model, which is the fail-safe direction.
pub fn shell_is_read_only(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return true;
    }
    let Ok(segments) = crate::exec_policy::Policy::default().decide(trimmed) else {
        // A command this parser cannot model is not a read: never guess.
        return false;
    };
    if segments.is_empty() {
        return true;
    }
    // One simple command only. v3.0.5 left every pipe and every chain to the
    // judge ("not obviously safe"), and that stays: this change was about
    // reading the words that ARE there, not about widening what counts as cheap.
    if segments.len() != 1 {
        return false;
    }
    segments.iter().all(segment_is_read_only)
}

/// v3.1.1 (P1-14): does a `sed` argv request in-place editing?
///
/// `-i` is not the only spelling: GNU/BSD sed accept it inside a short-option
/// cluster (`-ni`, `-Ei`, `-i.bak`) and GNU accepts `--in-place=SUFFIX`. All of
/// them rewrite the input file, so all of them are writers.
pub(crate) fn sed_in_place<'a>(args: impl IntoIterator<Item = &'a str>) -> bool {
    args.into_iter().any(|arg| {
        if arg == "--in-place" || arg.starts_with("--in-place=") {
            return true;
        }
        // Single-dash short-option cluster: `i` anywhere after the dash. Any
        // attached suffix (`-i.bak`) or other flags (`-Ei`/`-ni`) stay in the
        // same word. `--` long options and bare scripts are not clusters.
        arg.strip_prefix('-')
            .filter(|rest| !rest.is_empty() && !rest.starts_with('-'))
            .is_some_and(|rest| rest.contains('i'))
    })
}

/// Is this one simple command a reader?
///
/// The program must be on the table (compared by basename) and, for the
/// families that have a mutating sub-command, its first argument must be on
/// that family's read-only list. A segment that writes stdout is never a
/// reader: the redirect IS the write.
/// v3.1.1 (P1-14 rewrite): does a sed script contain a `w`/`W` write command,
/// an `e` execute command, or an `s///w` / `s///e` flag?
///
/// The old boundary scan only looked at the byte BEFORE `w`/`W`/`e`:
///   * every other delimiter (`s@a@b@w file`, `s|a|b|e`, `s#a#b#w f`) was
///     missed, so a writing/executing sed was classified as a reader and
///     auto-approved (P0-1 bypass);
///   * it ran on EVERY argv including file names and treated `/`, space and
///     the start of a word as boundaries, so a harmless
///     `sed -n 's/a/end/' error.rs` was refused as a writer.
/// This walks the script the way sed parses it: addresses are skipped, `s`/`y`
/// bodies are skipped with their arbitrary delimiter, and only a command
/// letter or a substitution FLAG can decide that the script writes or executes.
pub(crate) fn sed_script_writes_or_execs(script: &str) -> bool {
    let chars: Vec<char> = script.chars().collect();
    let n = chars.len();
    let mut i = 0usize;

    fn skip_escape(chars: &[char], i: &mut usize) {
        if *i < chars.len() {
            *i += 1;
            if *i < chars.len() && chars[*i] == '\n' {
                *i += 1;
            }
        }
    }
    /// Skip to the delimiter `d` (honouring `\d` escapes, and `[...]` bracket
    /// expressions when `bracket` is set). Returns the index AFTER the closing
    /// delimiter, or None when the body never closes.
    fn skip_delimited(chars: &[char], mut i: usize, d: char, bracket: bool) -> Option<usize> {
        while i < chars.len() {
            let c = chars[i];
            if c == '\\' {
                skip_escape(chars, &mut i);
                continue;
            }
            if bracket && c == '[' {
                i += 1;
                if i < chars.len() && chars[i] == '^' {
                    i += 1;
                }
                if i < chars.len() && chars[i] == ']' {
                    i += 1;
                }
                while i < chars.len() && chars[i] != ']' {
                    if chars[i] == '\\' {
                        skip_escape(chars, &mut i);
                    } else {
                        i += 1;
                    }
                }
                if i < chars.len() {
                    i += 1;
                }
                continue;
            }
            if c == d {
                return Some(i + 1);
            }
            i += 1;
        }
        None
    }
    /// Skip one address at `i`; returns true when one was consumed.
    fn skip_address(chars: &[char], i: &mut usize) -> bool {
        let start = *i;
        while *i < chars.len() && matches!(chars[*i], ' ' | '\t') {
            *i += 1;
        }
        if *i >= chars.len() {
            *i = start;
            return false;
        }
        let c = chars[*i];
        if c.is_ascii_digit() {
            while *i < chars.len() && chars[*i].is_ascii_digit() {
                *i += 1;
            }
            if *i < chars.len() && chars[*i] == '~' {
                *i += 1;
                while *i < chars.len() && chars[*i].is_ascii_digit() {
                    *i += 1;
                }
            }
            return true;
        }
        match c {
            '$' => {
                *i += 1;
                true
            }
            '+' | '~' => {
                *i += 1;
                while *i < chars.len() && chars[*i].is_ascii_digit() {
                    *i += 1;
                }
                true
            }
            '/' => match skip_delimited(chars, *i + 1, '/', true) {
                Some(next) => {
                    *i = next;
                    true
                }
                None => {
                    *i = start;
                    false
                }
            },
            '\\' => {
                // \cREGEXPc address (GNU): the delimiter is the next char.
                if *i + 1 < chars.len() {
                    let d = chars[*i + 1];
                    match skip_delimited(chars, *i + 2, d, true) {
                        Some(next) => {
                            *i = next;
                            true
                        }
                        None => {
                            *i = start;
                            false
                        }
                    }
                } else {
                    *i = start;
                    false
                }
            }
            _ => {
                *i = start;
                false
            }
        }
    }

    while i < n {
        while i < n && matches!(chars[i], ' ' | '\t' | '\n' | ';' | '}') {
            i += 1;
        }
        if i >= n {
            break;
        }
        if chars[i] == '#' {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        let mut had_addr = skip_address(&chars, &mut i);
        while i < n && matches!(chars[i], ' ' | '\t') {
            i += 1;
        }
        if i < n && chars[i] == ',' {
            i += 1;
            let _ = skip_address(&chars, &mut i);
            had_addr = true;
            while i < n && matches!(chars[i], ' ' | '\t') {
                i += 1;
            }
        }
        if had_addr {
            while i < n && matches!(chars[i], ' ' | '\t') {
                i += 1;
            }
            if i < n && chars[i] == '!' {
                i += 1;
            }
            while i < n && matches!(chars[i], ' ' | '\t') {
                i += 1;
            }
        }
        if i >= n {
            break;
        }
        let cmd = chars[i];
        i += 1;
        match cmd {
            'w' | 'W' | 'e' => return true,
            's' => {
                while i < n && matches!(chars[i], ' ' | '\t') {
                    i += 1;
                }
                let Some(&d) = chars.get(i) else { return false };
                if d == '\\' || d == '\n' {
                    return true;
                }
                let Some(after_pat) = skip_delimited(&chars, i + 1, d, true) else {
                    return true;
                };
                let Some(after_rep) = skip_delimited(&chars, after_pat, d, false) else {
                    return true;
                };
                i = after_rep;
                // Substitution flags run to `;` or end of line.
                while i < n && !matches!(chars[i], ';' | '\n') {
                    if matches!(chars[i], 'e' | 'w' | 'W') {
                        return true;
                    }
                    i += 1;
                }
            }
            'y' => {
                while i < n && matches!(chars[i], ' ' | '\t') {
                    i += 1;
                }
                let Some(&d) = chars.get(i) else { return false };
                if d == '\\' || d == '\n' {
                    return true;
                }
                let Some(after_src) = skip_delimited(&chars, i + 1, d, false) else {
                    return true;
                };
                let Some(after_dst) = skip_delimited(&chars, after_src, d, false) else {
                    return true;
                };
                i = after_dst;
            }
            // Commands whose remainder of line is text/filename payload: skip
            // the payload (escaped newlines continue it) so its words are not
            // mistaken for commands.
            'a' | 'i' | 'c' | 'r' | 'R' | 'b' | 't' | 'T' | ':' | 'q' | 'Q' | 'l' | 'L' => {
                while i < n && chars[i] != '\n' {
                    if chars[i] == '\\' && i + 1 < n && chars[i + 1] == '\n' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                }
            }
            '{' => {}
            'd' | 'D' | 'g' | 'G' | 'h' | 'H' | 'n' | 'N' | 'p' | 'P' | 'x' | 'F' | '=' | 'v'
            | 'z' | 'Z' | 'm' | 'M' => {}
            _ => {
                while i < n && !matches!(chars[i], ';' | '\n') {
                    i += 1;
                }
            }
        }
    }
    false
}

/// Collect the SCRIPT arguments of a `sed` argv, plus whether the script is
/// opaque (a `-f FILE` script could contain anything, so it is treated as a
/// writer rather than a reader).
pub(super) fn sed_scripts(args: &[String]) -> (Vec<String>, bool) {
    let mut scripts: Vec<String> = Vec::new();
    let mut opaque = false;
    let mut explicit = false;
    let mut positional_taken = false;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            if !explicit && !positional_taken && i < args.len() {
                scripts.push(args[i].clone());
            }
            break;
        }
        if let Some(rest) = a.strip_prefix("--expression=") {
            scripts.push(rest.to_string());
            explicit = true;
            i += 1;
            continue;
        }
        if a == "--expression" {
            explicit = true;
            if i + 1 < args.len() {
                scripts.push(args[i + 1].clone());
                i += 2;
            } else {
                opaque = true;
                i += 1;
            }
            continue;
        }
        if a.starts_with("--file=") {
            opaque = true;
            i += 1;
            continue;
        }
        if a == "--file" {
            opaque = true;
            i += if i + 1 < args.len() { 2 } else { 1 };
            continue;
        }
        if a.starts_with("--") {
            i += 1;
            continue;
        }
        if a.starts_with('-') && a.len() > 1 {
            let body = &a[1..];
            let mut consumed_next = false;
            for (pos, ch) in body.char_indices() {
                match ch {
                    'e' => {
                        explicit = true;
                        let rest = &body[pos + 1..];
                        if !rest.is_empty() {
                            scripts.push(rest.to_string());
                        } else if i + 1 < args.len() {
                            scripts.push(args[i + 1].clone());
                            consumed_next = true;
                        } else {
                            opaque = true;
                        }
                        break;
                    }
                    'f' => {
                        opaque = true;
                        let rest = &body[pos + 1..];
                        if rest.is_empty() && i + 1 < args.len() {
                            consumed_next = true;
                        }
                        break;
                    }
                    'i' => break,
                    _ => {}
                }
            }
            i += 1 + if consumed_next { 1 } else { 0 };
            continue;
        }
        if !explicit && !positional_taken {
            scripts.push(a.to_string());
            positional_taken = true;
        }
        i += 1;
    }
    (scripts, opaque)
}

/// Does a `sed` argv write files or execute commands (`-i`, `w`/`W`/`e`
/// commands, `s///w`/`s///e` flags, or an opaque `-f` script)?
pub(crate) fn sed_args_write_or_exec(args: &[String]) -> bool {
    let (scripts, opaque) = sed_scripts(args);
    opaque || scripts.iter().any(|s| sed_script_writes_or_execs(s))
}

pub(super) fn segment_is_read_only(segment: &crate::exec_policy::Segment) -> bool {
    if !segment.redirects.is_empty() {
        return false;
    }
    // A word the shell would EXPAND is not the word this table names, so
    // `cat${IFS}/x` cannot borrow the authority of `cat`.
    let expands = |word: &str| word.contains(['$', '`', '*', '?', '\u{7b}']);
    if expands(&segment.program)
        || segment
            .args
            .iter()
            .any(|arg| expands(arg) && arg.starts_with('-'))
    {
        return false;
    }
    let program = segment
        .program
        .rsplit('/')
        .next()
        .unwrap_or(&segment.program);
    let args = &segment.args;
    let first = args.first().map(String::as_str).unwrap_or("");
    // Flags that turn a reader into a writer or a launcher, anywhere in argv.
    let writes = args.iter().any(|arg| {
        arg == "--output"
            || arg.starts_with("--output=")
            || arg == "--in-place"
            || arg.starts_with("--in-place=")
            // v3.1.1 (P0-1 sibling): git can execute an external diff / textconv.
            || arg == "--ext-diff"
            || arg == "--textconv"
    });
    if writes {
        return false;
    }
    match program {
        "ls" | "cat" | "head" | "tail" | "grep" | "wc" | "pwd" | "echo" | "which" | "type"
        | "stat" | "file" | "diff" | "du" | "df" | "uname" | "whoami" | "date" | "basename"
        | "dirname" | "realpath" | "readlink" | "uniq" | "cut" | "tr" | "jq" | "true" | "false" => {
            true
        }
        // `sed -i` rewrites in place; plain sed filters stdin/stdout. v3.1.1
        // (P0-1 sibling): the w/W commands write files and e executes from inside
        // the script, so neither is a reader.
        "sed" => !sed_in_place(args.iter().map(String::as_str)) && !sed_args_write_or_exec(args),
        // `find -delete` deletes, `-exec`/`-fprint*` run or write.
        "find" => !args.iter().any(|arg| {
            arg == "-delete"
                || arg == "-exec"
                || arg == "-execdir"
                || arg == "-ok"
                || arg == "-okdir"
                || arg.starts_with("-fprint")
        }),
        // `rg --pre` runs an arbitrary program per file.
        "rg" => !args
            .iter()
            .any(|arg| arg == "--pre" || arg.starts_with("--pre=")),
        // `sort -o` writes the result to a file; --compress-program runs a program.
        "sort" => !args.iter().any(|arg| {
            arg == "-o"
                || (arg.starts_with("-o") && arg.len() > 2)
                || arg.starts_with("--compress-program")
        }),
        "git" => {
            matches!(
                first,
                "status"
                    | "diff"
                    | "log"
                    | "show"
                    | "rev-parse"
                    | "ls-files"
                    | "describe"
                    | "shortlog"
                    | "blame"
                    | "cat-file"
            ) || (first == "branch"
                && args[1..].iter().all(|arg| {
                    matches!(
                        arg.as_str(),
                        "-a" | "-r"
                            | "-v"
                            | "-vv"
                            | "--list"
                            | "--show-current"
                            | "--all"
                            | "--remotes"
                    )
                }))
        }
        "cargo" => {
            matches!(
                first,
                "check" | "test" | "build" | "clippy" | "metadata" | "tree" | "locate-project"
            ) && !args
                .iter()
                .any(|arg| arg == "--config" || arg.starts_with("--config="))
        }
        // `rustc`/`python`/`node` with a version flag only: anything else runs
        // a program (`-c`, a script path, a file).
        "rustc" | "python" | "python3" | "node" => {
            args.len() == 1 && matches!(first, "--version" | "-V" | "-v")
        }
        _ => false,
    }
}
