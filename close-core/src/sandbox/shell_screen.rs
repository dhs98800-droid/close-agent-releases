use super::*;

pub(super) fn program_basename(program: &str) -> &str {
    let p = program.trim();
    p.rsplit(|c| c == '/' || c == '\\').next().unwrap_or(p)
}

pub(super) fn is_shell(base: &str) -> bool {
    matches!(
        base,
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "ksh"
            | "fish"
            | "cmd"
            | "cmd.exe"
            | "powershell"
            | "powershell.exe"
            | "pwsh"
    )
}

/// Index of the argument carrying a shell's script text, if the shell was
/// asked to run one. Recognises the exact flags (-c, /c, -command, /command)
/// and POSIX short-option clusters such as -lc / -ec / -ic / -xc.
pub(super) fn shell_script_arg_index(base: &str, args: &[&str]) -> Option<usize> {
    let posix = matches!(base, "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish");
    let mut i = 0usize;
    while i < args.len() {
        let l = args[i].to_ascii_lowercase();
        if l == "-c" || l == "/c" || l == "-command" || l == "/command" {
            let idx = i + 1;
            return if idx < args.len() { Some(idx) } else { None };
        }
        if posix && l.starts_with('-') && !l.starts_with("--") {
            if l == "-o" {
                // -o takes an option name as the next word.
                i += 2;
                continue;
            }
            if l.len() > 2 {
                let cluster = &l[1..];
                if cluster.chars().all(|c| c.is_ascii_lowercase()) {
                    let has_c = cluster.contains('c');
                    // A short-option cluster containing o consumes its option
                    // name before the script operand.
                    let takes_arg = cluster.contains('o');
                    if has_c {
                        let idx = i + 1 + usize::from(takes_arg);
                        return if idx < args.len() { Some(idx) } else { None };
                    }
                    if takes_arg {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
            }
        }
        if !l.starts_with('-') && !l.starts_with('/') {
            break;
        }
        i += 1;
    }
    None
}

/// The script text a shell was asked to run, rejoined from the words after the
/// flag. One arg is the normal case; inside a script the shell was already
/// tokenised, so "bash -c 'rm -rf /'" arrives as several words and taking only
/// the first one screens the wrong string.
pub(super) fn shell_script_text(base: &str, args: &[&str]) -> Option<String> {
    let idx = shell_script_arg_index(base, args)?;
    let rest = args[idx..].join(" ");
    let mut text = rest.trim().to_string();
    let chars: Vec<char> = text.chars().collect();
    if chars.len() >= 2 {
        let first = chars[0];
        let last = chars[chars.len() - 1];
        if (first == '\'' || first == '"') && first == last {
            text = chars[1..chars.len() - 1].iter().collect();
        }
    }
    if text.trim().is_empty() {
        return None;
    }
    Some(text)
}

/// The script a shell was asked to run, whatever flag syntax was used.
pub(super) fn shell_script_arg<'a>(base: &str, args: &'a [String]) -> Option<&'a str> {
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let idx = shell_script_arg_index(base, &refs)?;
    refs.get(idx).copied()
}

/// Expand the env variables we still hand to children, so a screen sees the
/// same path the shell will. Unknown names are left verbatim.
pub(super) fn expand_env(script: &str, policy: &Policy) -> String {
    let env: Vec<(String, String)> = std::env::vars().map(|(k, v)| (k, v)).collect();
    let chars: Vec<char> = script.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '$' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let braced = chars.get(i + 1) == Some(&'{');
        let start = if braced { i + 2 } else { i + 1 };
        let mut end = start;
        while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
            end += 1;
        }
        if end == start {
            out.push('$');
            i += 1;
            continue;
        }
        let name: String = chars[start..end].iter().collect();
        let close = if braced {
            if chars.get(end) == Some(&'}') {
                end + 1
            } else {
                end
            }
        } else {
            end
        };
        if name == "PWD" {
            // The child runs in the policy workspace, so that is what the shell
            // will see. Expanding the parent's PWD would screen the wrong path.
            out.push_str(&policy.workspace().display().to_string());
            i = close;
            continue;
        }
        match env.iter().find(|(k, _)| *k == name) {
            Some((_, v)) => out.push_str(v),
            None => {
                out.push('$');
                out.push_str(&name);
            }
        }
        i = close;
    }
    out
}

pub(super) fn policy_roots(policy: &Policy) -> Vec<PathBuf> {
    let mut roots = vec![policy.workspace().to_path_buf()];
    if let Ok(t) = std::env::temp_dir().canonicalize() {
        roots.push(t);
    }
    roots.push(std::env::temp_dir());
    roots
}

/// A token that names an absolute path, with quotes and a leading ~ resolved.
pub(super) fn absolute_word(word: &str) -> Option<PathBuf> {
    let w = word.trim_matches(|c| c == '\'' || c == '"' || c == ',' || c == ')' || c == '(');
    if w.is_empty() || w.starts_with('-') {
        return None;
    }
    // v3.1.2 (P2-20): a Windows spelling may use backslashes anywhere. The
    // checker is deliberately conservative on every platform: `..\\` is still
    // a parent-directory walk and `\\\\server\\share` is still absolute.
    let norm = w.replace('\\', "/");
    if let Some(rest) = norm.strip_prefix("~/") {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
        return Some(PathBuf::from(home).join(rest));
    }
    if norm == "~" {
        return std::env::var_os("HOME").map(PathBuf::from);
    }
    if norm.starts_with('/') {
        // "/x" covers POSIX roots and, after normalisation, UNC "//server/share".
        return Some(PathBuf::from(w));
    }
    let b = norm.as_bytes();
    if b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/' {
        return Some(PathBuf::from(w));
    }
    None
}

/// A word that names a path this policy must judge: absolute, ~-rooted, or a
/// relative path that walks up. A plain relative name lives in the cwd (the
/// workspace), so it needs no check.
pub(super) fn resolve_arg(_policy: &Policy, cwd: &Path, word: &str) -> Option<PathBuf> {
    if let Some(p) = absolute_word(word) {
        return Some(p);
    }
    let w = word.trim_matches(|c| c == '\'' || c == '"' || c == ',' || c == ')' || c == '(');
    // v3.1.2 (P2-20): check parent-directory walks with EITHER separator, so
    // `..\\..\\secret.txt` on Windows reaches the outside-policy check.
    let norm = w.replace('\\', "/");
    if norm == ".." || norm.starts_with("../") || norm.contains("/../") || norm.ends_with("/..") {
        return Some(cwd.join(w));
    }
    None
}

/// Resolve a cd target against the script's current directory.
pub(super) fn resolve_cd(cwd: &Path, word: &str) -> PathBuf {
    let w = word.trim_matches(|c| c == '\'' || c == '"');
    if let Some(p) = absolute_word(w) {
        return p;
    }
    if w == "~" {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home);
        }
    }
    cwd.join(w)
}

pub(super) fn outside_policy(policy: &Policy, path: &Path) -> bool {
    let resolved = resolve(path);
    !policy_roots(policy).iter().any(|r| resolved.starts_with(r))
}

pub(super) fn guard_data_dir(word: &str) -> Option<&'static str> {
    let root = crate::journal::data_root();
    let lowered = word.replace('\\', "/");
    let root_s = root.to_string_lossy().replace('\\', "/");
    if !root_s.is_empty() && lowered.contains(&root_s) {
        return Some("Close's own data directory is off-limits to every command");
    }
    if lowered.contains("/.local/share/close") || lowered.contains("/.close-code") {
        return Some("Close's own data directory is off-limits to every command");
    }
    None
}

/// Drop redirection clauses before splitting into segments.
///
/// Without this a fd redirect like >&2 or 2>&1 splits the string at the & and
/// the segment after it starts with the fd number, which is not a program.
pub(super) fn strip_redirects(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let mut quote: Option<char> = None;
    while i < c.len() {
        if let Some(q) = quote {
            out.push(c[i]);
            if c[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c[i] == '\'' || c[i] == '"' {
            quote = Some(c[i]);
            out.push(c[i]);
            i += 1;
            continue;
        }
        if c[i] == '>' {
            let mut j = i + 1;
            while j < c.len() && (c[j] == '>' || c[j] == '&' || c[j].is_ascii_digit()) {
                j += 1;
            }
            while j < c.len() && (c[j] == ' ' || c[j] == '\t') {
                j += 1;
            }
            // A quoted target may contain spaces ("my file.txt"): consume the
            // WHOLE quoted word. Stopping at the first space leaves the closing
            // quote behind, the splitter then believes a quote is still open, and
            // every segment after it goes unscreened.
            if j < c.len() && (c[j] == '"' || c[j] == '\'') {
                let q = c[j];
                j += 1;
                while j < c.len() && c[j] != q {
                    if c[j] == '\\' {
                        j += 1;
                    }
                    j += 1;
                }
                if j < c.len() {
                    j += 1;
                }
            } else {
                while j < c.len()
                    && !c[j].is_whitespace()
                    && c[j] != ';'
                    && c[j] != '|'
                    && c[j] != '&'
                {
                    j += 1;
                }
            }
            out.push(' ');
            i = j;
            continue;
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// Index of the ) that closes the ( at `open`, counting nesting.
pub(super) fn matching_paren(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, ch) in chars.iter().enumerate().skip(open) {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Screen every command substitution recursively, then blank it out so the
/// outer split cannot be confused by separators inside the substituted text.
///
/// A refusal for anything unbalanced is deliberate: a screen that guesses is
/// worse than one that says no.
pub(super) fn expand_substitutions(script: &str, policy: &Policy) -> Result<String, String> {
    let chars: Vec<char> = script.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let mut quote: Option<char> = None;
    while i < chars.len() {
        if let Some(q) = quote {
            if chars[i] == q {
                quote = None;
            }
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if chars[i] == '\'' {
            quote = Some('\'');
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if chars[i] == '$' && chars.get(i + 1) == Some(&'(') {
            let Some(close) = matching_paren(&chars, i + 1) else {
                return Err(
                    "sandbox: unbalanced command substitution; refusing to guess what it runs."
                        .to_string(),
                );
            };
            if chars.get(i + 2) == Some(&'(') {
                // v4.0.0 (N7-followup): arithmetic expansion $(( ... )), not a
                // command substitution. Its expression is data, but any nested
                // $(...) / backtick substitution inside it still runs, so
                // screen only those recursively.
                let expr_end = close.saturating_sub(1);
                if expr_end < i + 3 {
                    return Err(
                        "sandbox: unbalanced arithmetic expansion; refusing to guess what it runs."
                            .to_string(),
                    );
                }
                let expr: String = chars[i + 3..expr_end].iter().collect();
                screen_embedded_substitutions(&expr, policy)?;
                out.push('_');
                i = close + 1;
                continue;
            }
            let inner: String = chars[i + 2..close].iter().collect();
            screen_shell_script(&inner, policy)?;
            out.push('_');
            i = close + 1;
            continue;
        }
        if chars[i] == '`' {
            let Some(close) = (i + 1..chars.len()).find(|&j| chars[j] == '`') else {
                return Err(
                    "sandbox: unbalanced backtick substitution; refusing to guess what it runs."
                        .to_string(),
                );
            };
            let inner: String = chars[i + 1..close].iter().collect();
            screen_shell_script(&inner, policy)?;
            out.push('_');
            i = close + 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    Ok(out)
}

/// Screen command substitutions nested inside an arithmetic expression
/// ($(( ... ))). The arithmetic body itself is data, but `$(...)` and
/// backticks inside it still execute in the shell.
pub(super) fn screen_embedded_substitutions(script: &str, policy: &Policy) -> Result<(), String> {
    let chars: Vec<char> = script.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' && chars.get(i + 1) == Some(&'(') {
            let Some(close) = matching_paren(&chars, i + 1) else {
                return Err(
                    "sandbox: unbalanced command substitution inside arithmetic expansion; refusing to guess what it runs."
                        .to_string(),
                );
            };
            let inner: String = chars[i + 2..close].iter().collect();
            screen_shell_script(&inner, policy)?;
            i = close + 1;
            continue;
        }
        if chars[i] == '`' {
            let Some(close) = (i + 1..chars.len()).find(|&j| chars[j] == '`') else {
                return Err(
                    "sandbox: unbalanced backtick substitution inside arithmetic expansion; refusing to guess what it runs."
                        .to_string(),
                );
            };
            let inner: String = chars[i + 1..close].iter().collect();
            screen_shell_script(&inner, policy)?;
            i = close + 1;
            continue;
        }
        i += 1;
    }
    Ok(())
}

/// Split on shell separators, but never inside quotes.
///
/// Without this, `python3 -c "import sys; sys.stdout.write(...)"` split at the
/// semicolon inside the string and the screen read Python source as a program.
pub(super) fn split_segments(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in s.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            cur.push(ch);
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            cur.push(ch);
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            cur.push(ch);
            continue;
        }
        if ch == ';' || ch == '|' || ch == '&' {
            out.push(std::mem::take(&mut cur));
            continue;
        }
        cur.push(ch);
    }
    out.push(cur);
    out
}

/// True when a fragment still begins with quoting we failed to strip.
///
/// A nested shell that arrives here with a leading quote (or a backslash-escaped
/// one) means the layer above could not read its quoting; screening it would
/// blame a program for what is really a parsing limit.
pub(super) fn looks_like_an_unstripped_quote(s: &str) -> bool {
    let first = s.trim_start();
    first.starts_with("\"") || first.starts_with("'") || first.starts_with("\\")
}

/// True when a fragment has an odd number of unescaped quotes of either kind.
pub(super) fn quotes_are_unbalanced(s: &str) -> bool {
    let chars: Vec<char> = s.chars().collect();
    let mut single = 0usize;
    let mut double = 0usize;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' {
            i += 2;
            continue;
        }
        if chars[i] == '\'' {
            single += 1;
        } else if chars[i] == '"' {
            double += 1;
        }
        i += 1;
    }
    single % 2 == 1 || double % 2 == 1
}

/// Screen a shell string against the policy.
///
/// Order: expand what the shell would expand, refuse anything unparseable,
/// then per segment check the head program, and for mutating heads check every
/// absolute argument against the writable roots. Redirect targets are checked
/// the same way. This is a SCREEN, not a proof — it is deterministic, it runs
/// on every platform, and it refuses rather than guesses.
pub fn screen_shell_script(script: &str, policy: &Policy) -> Result<(), String> {
    if script.contains("<<") {
        // A heredoc body is data until the terminator. Screening it as commands
        // refused legitimate scripts (the body lines are not programs), so this
        // is an explicit boundary rather than a confusing false rejection.
        return Err(
            "sandbox: heredocs are not screened. Write the content with a file tool, \
             or put the script in a file and run it explicitly."
                .to_string(),
        );
    }
    let expanded = expand_env(script, policy);
    let expanded = expand_substitutions(&expanded, policy)?;
    for word in expanded.split_whitespace() {
        if let Some(reason) = guard_data_dir(word) {
            return Err(format!("sandbox: {reason}."));
        }
    }
    // v3.0.6 (P1): EVERY target, not just the first one.
    for target in redirect_targets(&expanded, policy) {
        if outside_policy(policy, &target) {
            return Err(format!(
                "sandbox: redirection to '{}' is outside the workspace. Write inside the \
                 workspace or use a file tool.",
                target.display()
            ));
        }
    }
    let for_split = strip_redirects(&expanded);
    let normalized = for_split.replace('\r', ";").replace('\n', ";");
    // The script's own working directory: `cd sub && rm ../build` is INSIDE the
    // workspace even though the raw word starts with "..". Resolving against
    // the workspace root only made that legitimate form refused.
    let mut cwd = policy.workspace().to_path_buf();
    for segment in split_segments(&normalized) {
        let seg = segment.trim();
        if seg.is_empty() {
            continue;
        }
        let words: Vec<&str> = seg.split_whitespace().collect();
        let mut idx = 0;
        let mut structural = false;
        while idx < words.len() {
            let w = words[idx];
            if w.contains('=') && !w.starts_with('-') {
                idx += 1;
                continue;
            }
            // v3.0.6 (P2): a for/select/case HEADER holds no command -- its body
            // is a later segment, which is screened on its own. `function` and a
            // `name()` definition are NOT headers: the body can sit on the same
            // line, and skipping the whole segment meant `f() { rm -rf /; }` was
            // never read at all.
            if matches!(w, "for" | "select" | "case") {
                structural = true;
                break;
            }
            // Skip the definition keyword and the function NAME; keep reading.
            if w == "function" || w.ends_with("()") {
                idx += 1;
                continue;
            }
            if matches!(
                w,
                "!" | "time"
                    | "nohup"
                    | "command"
                    | "builtin"
                    | "env"
                    | "exec"
                    | "do"
                    | "done"
                    | "then"
                    | "else"
                    | "elif"
                    | "while"
                    | "until"
                    | "if"
                    | "fi"
                    | "esac"
                    | "{"
                    | "}"
            ) {
                idx += 1;
                continue;
            }
            break;
        }
        if structural || idx >= words.len() {
            continue;
        }
        let base = program_basename(words[idx]).to_ascii_lowercase();
        if FORBIDDEN_PROGRAMS.contains(&base.as_str()) {
            return Err(format!(
                "sandbox: '{base}' is not allowed (privilege or system control is out of \
                 policy). Set [tools] sandbox = \"danger\" to opt out explicitly."
            ));
        }
        if NETWORK_PROGRAMS.contains(&base.as_str()) {
            return Err(format!(
                "sandbox: '{base}' is a network program and is refused. The agent's own network \
                 is not run through a shell; use the search/fetch tools."
            ));
        }
        if !ALLOWED_PROGRAMS.contains(&base.as_str()) && !SHELL_BUILTINS.contains(&base.as_str()) {
            return Err(format!(
                "sandbox: '{base}' is not in the program allowlist, so this shell string is \
                 refused. Use a dedicated tool, or set [tools] sandbox = \"danger\" explicitly."
            ));
        }
        if base == "cd" {
            if let Some(target) = words.get(idx + 1) {
                let next = resolve(&resolve_cd(&cwd, target));
                if outside_policy(policy, &next) {
                    return Err(format!(
                        "sandbox: 'cd {target}' leaves the workspace; the rest of the script \
                         would run outside the policy."
                    ));
                }
                cwd = next;
            }
            continue;
        }
        if is_shell(&base) {
            // sh -c "bash -c '...'" hid a second script behind the first one.
            if let Some(inner) = shell_script_text(&base, &words[idx + 1..]) {
                if quotes_are_unbalanced(&inner) || looks_like_an_unstripped_quote(&inner) {
                    // Refusing is right; blaming the program was not. Say what
                    // this screen can and cannot read.
                    return Err(format!(
                        "sandbox: nested shell quoting is deeper than this screen can read \
                         ('{base}' inside a shell string). Put the script in a file and run it explicitly."
                    ));
                }
                screen_shell_script(&inner, policy)?;
            }
        }
        if MUTATING_PROGRAMS.contains(&base.as_str()) {
            for w in &words[idx + 1..] {
                if let Some(path) = resolve_arg(policy, &cwd, w) {
                    if outside_policy(policy, &path) {
                        return Err(format!(
                            "sandbox: '{base}' may not touch '{}' — outside the workspace.",
                            path.display()
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Every redirection target in a script that resolves to somewhere.
///
/// v3.0.6 (P1): this used to return the FIRST target only, and the caller
/// checked that one. `echo x > ok.txt > /etc/passwd` therefore passed the screen:
/// the shell opens the LAST redirection for stdout, so the write the policy
/// never looked at is the one that happens.
pub(super) fn redirect_targets(script: &str, policy: &Policy) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let chars: Vec<char> = script.chars().collect();
    let mut i = 0;
    let mut quote: Option<char> = None;
    while i < chars.len() {
        if let Some(q) = quote {
            if chars[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if chars[i] == '\'' || chars[i] == '"' {
            quote = Some(chars[i]);
            i += 1;
            continue;
        }
        if chars[i] != '>' {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < chars.len() && (chars[j] == '>' || chars[j] == '&' || chars[j].is_ascii_digit()) {
            j += 1;
        }
        while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
            j += 1;
        }
        let word: String;
        if j < chars.len() && (chars[j] == '"' || chars[j] == '\'') {
            let q = chars[j];
            j += 1;
            let start = j;
            while j < chars.len() && chars[j] != q {
                if chars[j] == '\\' {
                    j += 1;
                }
                j += 1;
            }
            word = chars[start..j.min(chars.len())].iter().collect();
            if j < chars.len() {
                j += 1;
            }
        } else {
            let start = j;
            while j < chars.len()
                && !chars[j].is_whitespace()
                && chars[j] != ';'
                && chars[j] != '&'
                && chars[j] != '|'
            {
                j += 1;
            }
            word = chars[start..j].iter().collect();
        }
        if let Some(p) = resolve_arg(policy, policy.workspace(), &word) {
            if !is_dev_null(&p) && !out.contains(&p) {
                out.push(p);
            }
        }
        i = j;
    }
    out
}

/// Environment variables that survive into a child process.
///
/// Toolchains need their homes and the locale; anything shaped like a secret is
/// dropped. Pure function so it can be tested without touching the process env.
pub fn filtered_env<I>(vars: I) -> Vec<(std::ffi::OsString, std::ffi::OsString)>
where
    I: Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
{
    const KEEP: &[&str] = &[
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "TERM",
        "TMPDIR",
        "TEMP",
        "TMP",
        "PWD",
        "LANG",
        "LANGUAGE",
        "SYSTEMROOT",
        "COMSPEC",
        "PATHEXT",
        "WINDIR",
        "APPDATA",
        "LOCALAPPDATA",
        "USERPROFILE",
        "PROGRAMDATA",
        "PROGRAMFILES",
        "NUMBER_OF_PROCESSORS",
        "OS",
        "HOMEDRIVE",
        "HOMEPATH",
    ];
    const KEEP_PREFIX: &[&str] = &[
        "LC_",
        "CARGO_",
        "RUSTUP_",
        "GIT_",
        "SSH_",
        "XDG_",
        "PYTHON",
        "VIRTUAL_ENV",
        "NODE_",
        "NPM_",
        "JAVA_",
        "MAVEN_",
        "GRADLE_",
        "GOPATH",
        "GOROOT",
        "DOTNET_",
        "CONDA_",
        "PIP_",
        "DENO_",
        "BUN_",
    ];
    const DROP: &[&str] = &[
        "KEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "CREDENTIAL",
        "COOKIE",
        "SESSION",
        "AUTH",
    ];
    let mut out = Vec::new();
    for (k, v) in vars {
        let name = k.to_string_lossy().to_ascii_uppercase();
        if DROP.iter().any(|m| name.contains(m)) {
            continue;
        }
        if KEEP.iter().any(|x| name == *x) || KEEP_PREFIX.iter().any(|p| name.starts_with(p)) {
            out.push((k, v));
        }
    }
    out
}

pub(super) fn scrub_env(c: &mut Command) {
    c.env_clear();
    for (k, v) in filtered_env(std::env::vars_os()) {
        c.env(k, v);
    }
}

pub(super) fn plain(program: &str, args: &[String]) -> Command {
    let mut c = Command::new(program);
    c.args(args);
    c
}
