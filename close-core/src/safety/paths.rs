use super::*;

/// Normalize a path for matching.
pub(super) fn normalize(p: &str) -> String {
    p.replace('\\', "/").trim_matches('/').to_lowercase()
}

/// Tools that only READ from disk. They are allowed to reach the user's
/// uploaded attachments (see [`under_attachments`]).
pub(super) fn is_read_tool(tool: &str) -> bool {
    matches!(
        tool,
        "read_file"
            | "smart_read"
            | "smart_context"
            | "smart_grep"
            | "smart_patch"
            | "smart_test"
            | "list_dir"
            | "directory_tree"
            | "glob_files"
            | "grep_files"
            | "find_symbol"
            | "find_references"
    )
}

/// True when the (already normalized) path points inside the data dir's
/// `attachments/` subtree — the user's UPLOADED files. These are not the
/// agent's bookkeeping; the runtime explicitly tells the model to read them,
/// so read-only tools must be able to reach them.
pub(super) fn resolve_dot_segments(path: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    out
}

/// True when the (already normalized) candidate points inside the
/// directory `dir` - either the directory itself or something below it.
///
/// `..` segments are resolved first, so a path cannot borrow an exemption by
/// walking out of the directory it names.
pub(super) fn path_is_under_dir(candidate: &str, dir: &str) -> bool {
    let trimmed = candidate.trim_matches(|c| {
        matches!(
            c,
            '\'' | '"' | ',' | '(' | ')' | '[' | ']' | '{' | '}' | ';' | '&' | '|'
        )
    });
    if trimmed.is_empty() {
        return false;
    }
    let resolved = resolve_dot_segments(trimmed).join("/");
    resolved == dir || resolved.starts_with(&format!("{dir}/"))
}

/// True when the (already normalized) path points inside one of the data
/// directory's own subtrees.
///
/// `leaf` is the subdirectory name under the data root.
fn under_data_subtree(norm: &str, leaf: &str) -> bool {
    let root = crate::journal::data_root();
    let root_norm = normalize(&root.to_string_lossy());
    if root_norm.is_empty() {
        return false;
    }
    let dir = format!("{root_norm}/{leaf}");
    // A direct path argument: normalize .. before comparing, so
    // attachments/../plans/... cannot borrow the attachment exemption.
    if path_is_under_dir(norm, &dir) {
        return true;
    }
    // Shell commands / mixed text: inspect each path-like token, still after
    // lexical .. resolution and boundary matching (never a bare contains).
    for token in norm.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ';' | '|'
                    | '&'
                    | '<'
                    | '>'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | ','
                    | '\''
                    | '"'
                    | '`'
            )
    }) {
        if token.is_empty() {
            continue;
        }
        let candidate = token.rsplit_once('=').map(|(_, v)| v).unwrap_or(token);
        if candidate.contains(&dir) && path_is_under_dir(candidate, &dir) {
            return true;
        }
    }
    false
}

/// True when the (already normalized) path points inside the data dir's
/// `attachments/` subtree - the user's UPLOADED files. These are not the
/// agent's bookkeeping; the runtime explicitly tells the model to read them,
/// so read-only tools must be able to reach them.
pub(super) fn under_attachments(norm: &str) -> bool {
    under_data_subtree(norm, "attachments")
}

/// v5.3.1: true when the (already normalized) path points inside the LOCAL
/// archive of oversized tool outputs (`<data>/tool-outputs/`).
///
/// The archive holds the text a tool printed, so the conversation can keep
/// only a summary plus a reference. A read-only tool must be able to read
/// that file back - exactly like the attachments subtree - while every other
/// tool stays blocked.
pub(super) fn under_tool_outputs(norm: &str) -> bool {
    under_data_subtree(norm, crate::tool_output_archive::ARCHIVE_DIR_NAME)
}

/// The user's home directory, normalized. `HOME` is the POSIX spelling,
/// `USERPROFILE` the Windows one.
pub(super) fn home_dir() -> String {
    normalize(
        &std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap_or_default(),
    )
}

/// `%LOCALAPPDATA%` (Windows) — the parent of the Windows data root.
pub(super) fn local_app_data() -> String {
    normalize(&std::env::var("LOCALAPPDATA").unwrap_or_default())
}

/// `~/.local/share` — the POSIX parent of the data root, and the default
/// value of `XDG_DATA_HOME`.
pub(super) fn xdg_data_home() -> String {
    let explicit = normalize(&std::env::var("XDG_DATA_HOME").unwrap_or_default());
    if !explicit.is_empty() {
        return explicit;
    }
    let home = home_dir();
    if home.is_empty() {
        String::new()
    } else {
        format!("{home}/.local/share")
    }
}

/// Rewrite the shell-level indirection a command may use around a variable
/// reference, so that ONE substitution table covers bash, zsh, cmd and
/// PowerShell:
///
/// * `${VAR:-default}` / `${VAR:=default}` / `${VAR-default}` → `${VAR}`
///   (the default value is irrelevant: we always expand the variable itself)
/// * `$env:VAR` → `$VAR`  (PowerShell)
/// * `${env:VAR}` → `${VAR}` (PowerShell)
pub(super) fn expand_shell_syntax(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        // `$env:NAME` -> `$NAME`
        if chars[i] == '$'
            && i + 4 < chars.len()
            && chars[i + 1] == 'e'
            && chars[i + 2] == 'n'
            && chars[i + 3] == 'v'
            && chars[i + 4] == ':'
        {
            out.push('$');
            i += 5;
            continue;
        }
        // `${...}` -> `${NAME}`
        if chars[i] == '$' && i + 1 < chars.len() && chars[i + 1] == '{' {
            if let Some(off) = (i + 2..chars.len()).find(|&j| chars[j] == '}') {
                let inner: String = chars[i + 2..off].iter().collect();
                // Strip the PowerShell `env:` prefix BEFORE splitting on the
                // default-value separators, otherwise `${env:LOCALAPPDATA}`
                // would collapse to `${env}` instead of `${localappdata}`.
                let inner = inner.trim();
                let inner = inner.strip_prefix("env:").unwrap_or(inner);
                let raw = inner
                    .split(|c| c == ':' || c == '-' || c == '+' || c == '?' || c == '=')
                    .next()
                    .unwrap_or("")
                    .trim();
                out.push_str("${");
                out.push_str(raw);
                out.push('}');
                i = off + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Replace `$NAME` with `value`, but only where the variable name is not
/// followed by another word character — so `$home` does not match inside
/// `$homer`.
pub(super) fn subst_bare_var(chars: &[char], name: &str, value: &str) -> String {
    let pat: Vec<char> = format!("${name}").chars().collect();
    let n = pat.len();
    let mut out = String::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        if i + n <= chars.len() && chars[i..i + n] == pat[..] {
            let next_ok = i + n >= chars.len()
                || !(chars[i + n].is_ascii_alphanumeric() || chars[i + n] == '_');
            if next_ok {
                out.push_str(value);
                i += n;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Replace a leading `~` with the home directory. `~` is only expanded when it
/// starts a path segment — i.e. it is preceded by the start of the string, a
/// space or a shell/path separator, and it is not followed by a word character
/// (so `~user` and `foo~bar` are left alone).
pub(super) fn subst_tilde(chars: &[char], home: &str) -> String {
    let mut out = String::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '~' {
            let prev_ok = i == 0 || {
                let c = chars[i - 1];
                c.is_whitespace()
                    || c == '/'
                    || c == '"'
                    || c == '\''
                    || c == '='
                    || c == ':'
                    || c == '('
            };
            let next_ok = i + 1 >= chars.len()
                || !(chars[i + 1].is_ascii_alphanumeric() || chars[i + 1] == '_');
            if prev_ok && next_ok {
                out.push_str(home);
                i += 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// v1.0.68: expand the shell/OS shorthands a command could use instead of a
/// literal absolute path (`~`, `$HOME`, `%LOCALAPPDATA%`, ...). Without this a
/// command like `rm -rf ~/.local/share/close` never matched the data root.
///
/// The table below used to know only five spellings. A 1.0.68 audit showed
/// five more slipped through — `$XDG_DATA_HOME`, `${HOME:-/root}`,
/// `$env:LOCALAPPDATA` (PowerShell, the default shell on Windows),
/// `$LOCALAPPDATA` and `$USERPROFILE` — each of which could delete the whole
/// data directory. Every known spelling is now covered, and the expansion runs
/// to a fixed point so combinations (`${HOME:-/root}/.local/share/close`)
/// resolve too.
pub(super) fn path_variants(norm: &str) -> Vec<String> {
    let home = home_dir();
    let local = local_app_data();
    let xdg = xdg_data_home();

    let base = expand_shell_syntax(norm);
    let mut out: Vec<String> = vec![norm.to_string(), base.clone()];
    out.dedup();

    // (name, value): `$name`, `${name}` and `%name%` are all expanded.
    let mut subs: Vec<(&str, &str)> = Vec::new();
    if !home.is_empty() {
        subs.push(("home", &home));
        subs.push(("userprofile", &home));
    }
    if !local.is_empty() {
        subs.push(("localappdata", &local));
    }
    if !xdg.is_empty() {
        subs.push(("xdg_data_home", &xdg));
    }

    let mut cur = base;
    for _ in 0..8 {
        let mut changed = false;
        for (name, value) in &subs {
            let next = cur.replace(&format!("${{{name}}}"), value);
            let next = next.replace(&format!("%{name}%"), value);
            let next = subst_bare_var(&next.chars().collect::<Vec<char>>(), name, value);
            if next != cur {
                cur = next;
                changed = true;
            }
        }
        if !home.is_empty() {
            let next = subst_tilde(&cur.chars().collect::<Vec<char>>(), &home);
            if next != cur {
                cur = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    if !cur.is_empty() && !out.iter().any(|v| v == &cur) {
        out.push(cur);
    }
    out
}

/// Every textual form that can designate the data root. The absolute root
/// plus the path relative to the home directory (e.g. `.local/share/close`),
/// which also catches a command that `cd`s around and uses a relative path.
pub(super) fn data_root_aliases() -> Vec<String> {
    let root = normalize(&crate::journal::data_root().to_string_lossy());
    if root.is_empty() {
        return Vec::new();
    }
    let mut aliases = vec![root.clone()];
    let home = home_dir();
    if !home.is_empty() {
        if let Some(rel) = root.strip_prefix(&format!("{home}/")) {
            if !rel.is_empty() {
                aliases.push(rel.to_string());
            }
        }
    }
    aliases
}

/// The data root's PARENT directory (e.g. `~/.local/share`, `%LOCALAPPDATA%`).
/// A recursive delete of that directory takes the data directory with it.
pub(super) fn data_root_parent() -> String {
    let root = normalize(&crate::journal::data_root().to_string_lossy());
    match root.rfind('/') {
        Some(i) => root[..i].to_string(),
        None => String::new(),
    }
}

/// Byte offset of a recursive-delete marker in `text`, if there is one.
/// Covers `rm -rf`, `rm -fr`, `rm -r`, `rmdir`, `Remove-Item`, `rd /s`,
/// `del /s` and the Python equivalents.
pub(super) fn recursive_delete_marker(text: &str) -> Option<usize> {
    let lower = text.to_lowercase();
    for m in [
        "shutil.rmtree",
        "os.rmdir",
        "os.remove",
        "os.unlink",
        "rmtree",
        "remove-item",
        "removeitem",
        "rmdir",
        "rd /s",
        "del /s",
    ] {
        if let Some(i) = lower.find(m) {
            return Some(i);
        }
    }
    // `rm` with a recursive flag.
    let mut from = 0;
    while let Some(pos) = lower[from..].find("rm ") {
        let abs = from + pos;
        let boundary_ok = abs == 0 || {
            let c = lower.as_bytes()[abs - 1] as char;
            !c.is_ascii_alphanumeric() && c != '_' && c != '-'
        };
        if boundary_ok {
            let flag = lower[abs + 3..].split_whitespace().next().unwrap_or("");
            if flag.starts_with('-') && flag.contains('r') {
                return Some(abs);
            }
        }
        from = abs + 3;
    }
    None
}

/// True when `parent` appears in `text` as a WHOLE path argument (not as a
/// prefix of a longer sub-path). `rm -rf ~/.local/share` and
/// `rm -rf ~/.local/share/` both qualify; `rm -rf ~/.local/share/fonts` does
/// not.
pub(super) fn parent_referenced_as_whole(text: &str, parent: &str) -> bool {
    if parent.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(pos) = text[from..].find(parent) {
        let abs = from + pos;
        let after = &text[abs + parent.len()..];
        let hit = if after.is_empty() {
            true
        } else if after.starts_with('/') {
            // `parent/` (trailing slash) still deletes the whole directory;
            // `parent/sub` does not.
            after[1..]
                .split(|c: char| {
                    c.is_whitespace() || c == ';' || c == '&' || c == '|' || c == '"' || c == '\''
                })
                .next()
                .unwrap_or("")
                .is_empty()
        } else {
            !after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        };
        if hit {
            return true;
        }
        from = abs + parent.len();
    }
    false
}

/// Heuristic: does the given code/path reference Close's own data directory
/// (journal/trash/db)? These must NEVER be modified/deleted and this rule can
/// never be overridden. The `attachments/` subtree is exempt for read-only
/// tools (it holds the user's uploaded files).
pub(super) fn hits_close_data(tool: &str, text: &str) -> bool {
    let norm = normalize(text);
    if norm.contains("close_journal") || norm.contains("close_trash") || norm.contains("close.db") {
        return true;
    }
    let root = crate::journal::data_root();
    let root_norm = normalize(&root.to_string_lossy());
    if root_norm.is_empty() {
        return false;
    }
    let variants = path_variants(&norm);
    let aliases = data_root_aliases();
    for variant in &variants {
        for alias in &aliases {
            if variant.contains(alias.as_str()) {
                if under_attachments(variant) && is_read_tool(tool) {
                    continue;
                }
                // v5.3.1: the local archive of oversized tool outputs. A
                // read-only tool may read an archived output back - that is
                // the whole point of the archive. Every other tool stays
                // blocked, so the agent cannot rewrite or delete it.
                if under_tool_outputs(variant) && is_read_tool(tool) {
                    continue;
                }
                return true;
            }
        }
    }

    // v1.0.68: a recursive delete aimed at the data root's PARENT takes the
    // data directory down with it. This is the belt-and-braces rule the audit
    // asked for: it no longer depends on enumerating every possible way of
    // spelling the data root, because it matches the parent directory itself.
    // It is gated on an actual recursive-delete marker so that merely listing
    // the parent (`ls ~/.local/share`) is not blocked.
    let parent = data_root_parent();
    if !parent.is_empty() {
        for variant in &variants {
            // The marker and the parent reference must be located in the SAME
            // string — `norm` and `variant` have different offsets.
            let Some(marker) = recursive_delete_marker(variant) else {
                continue;
            };
            let Some(pos) = variant.find(parent.as_str()) else {
                continue;
            };
            // Only the same command segment counts: `rm -rf ./build && ls
            // ~/.local/share` must not be blocked.
            let lo = marker.min(pos);
            let hi = pos.max(lo);
            let between = &variant[lo..hi];
            if !between.contains(';')
                && !between.contains("&&")
                && !between.contains("||")
                && !between.contains('|')
                && !between.contains('\n')
                && parent_referenced_as_whole(variant, &parent)
            {
                return true;
            }
        }
    }
    false
}

pub(super) fn collect_strings(v: &Value) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(v: &Value, out: &mut Vec<String>, depth: usize) {
        if depth > 12 {
            return;
        }
        match v {
            Value::String(s) => out.push(s.clone()),
            Value::Array(a) => {
                for item in a {
                    walk(item, out, depth + 1);
                }
            }
            Value::Object(o) => {
                for (key, item) in o {
                    // v2.1: PROSE fields are not paths and not commands. Scanning
                    // them made every dispatch that MENTIONED close.db a blocked
                    // call: close_plan / close_dispatch / spawn_agent all died with
                    // "targets Close's own journal/trash/database", which is why the
                    // Close orchestrator could not delegate at all. The path and
                    // command fields below are still scanned.
                    if PROSE_KEYS.contains(&key.as_str()) {
                        continue;
                    }
                    walk(item, out, depth + 1);
                }
            }
            _ => {}
        }
    }
    walk(v, &mut out, 0);
    out
}

/// Normalise a path for root checks: separators unify, case folds, and a
/// trailing slash is dropped. Unlike `normalize` this KEEPS the leading slash,
/// because "/etc" and "etc" must not be confused.
pub(super) fn norm_abs(p: &str) -> String {
    let s = p.trim().replace('\\', "/").to_lowercase();
    s.trim_end_matches('/').to_string()
}

/// Lexically resolve a path against `cwd`: separators unify, `.`/`..` are
/// applied, and a relative path is expanded from `cwd`.
///
/// v1.0.126 (review §13 item 4): the old check was a pure string prefix on the
/// RAW argument, so `/etc/../home/user/x` was reported as a system path (it is
/// `/home/user/x`) and `/tmp/../etc/passwd` was missed (it IS `/etc/passwd`).
/// This is a lexical resolution, not a filesystem one: it never touches the
/// disk, so a symlink can still point anywhere (the sandbox is the mechanical
/// boundary; this table only decides whether to ASK).
pub(super) fn lex_path(p: &str, cwd: &str) -> String {
    let raw = p.trim().replace('\\', "/");
    if raw.is_empty() {
        return String::new();
    }
    let lower = raw.to_lowercase();
    let (mut out, rest) = if let Some(r) = lower.strip_prefix('/') {
        (String::new(), r)
    } else if lower.len() >= 2 && lower.as_bytes()[1] == b':' {
        // Windows drive-absolute (`c:/Windows/...`): keep the drive root.
        let mut drive = String::new();
        drive.push_str(&lower[..2]);
        (drive, lower[2..].trim_start_matches('/'))
    } else {
        (norm_abs(cwd), lower.as_str())
    };
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if let Some(pos) = out.rfind('/') {
                    out.truncate(pos);
                } else if out.len() > 2 && out.as_bytes().get(1) == Some(&b':') {
                    // "c:.." — cannot go above the drive; leave the drive.
                }
            }
            s => {
                out.push('/');
                out.push_str(s);
            }
        }
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

pub(super) fn is_system_path(p: &str, cwd: &str) -> bool {
    let n = lex_path(p, cwd);
    if n.is_empty() {
        return false;
    }
    SYSTEM_ROOTS
        .iter()
        .any(|root| n == *root || n.starts_with(&format!("{root}/")))
}

/// True when `hay` contains `needle` as a standalone phrase: the characters
/// around it must not continue a word. Prevents "npm install" matching inside a
/// filename and "/etc" matching "/etcd".
pub(super) fn has_phrase(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(pos) = hay[from..].find(needle) {
        let start = from + pos;
        let end = start + needle.len();
        let before_ok = hay[..start]
            .chars()
            .next_back()
            .map(|c| !(c.is_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(true);
        let after_ok = hay[end..]
            .chars()
            .next()
            .map(|c| !(c.is_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(true);
        if before_ok && after_ok {
            return true;
        }
        from = end;
        if from >= hay.len() {
            break;
        }
    }
    false
}

/// The first word of every command segment (`;`, `&&`, `|`, newline). Used for
/// verbs that only mean "delete" in command position: `git log --format=…` is
/// not `format`, and a file called `rm.md` is not `rm`.
pub(super) fn command_starts_with(command: &str, word: &str) -> bool {
    for seg in command.split(|c| c == ';' || c == '\n' || c == '|' || c == '&') {
        let mut words = seg.split_whitespace();
        let mut first = words.next().unwrap_or("");
        // `sudo rm …` and `env FOO=1 rm …` keep the real verb further right.
        while matches!(first, "sudo" | "env" | "nohup" | "command" | "time") {
            first = match words.next() {
                Some(w) => w,
                None => break,
            };
        }
        if first == word {
            return true;
        }
    }
    false
}
