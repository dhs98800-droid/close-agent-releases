#!/usr/bin/env python3
"""List every platform-only API that is NOT cfg-guarded.

A hit counts as guarded only when something really gates it. The scan is
lexical (strings and both comment styles are stripped first) and
brace-aware, so it knows which blocks are open at a hit and which
attribute belongs to the construct that opened each one.

Accepted shapes, all of which occur in this tree:

  1. `#[cfg(unix)]` on the statement itself — `let`, `use`, `extern "C" fn`
  2. `#[cfg(unix)] { … }` — a bare, attribute-decorated block
  3. `#[cfg(unix)]` on a fn / impl / mod, including multi-line signatures
  4. `if cfg!(…) { … }` when the arm really contains the hit
  5. an earlier `#[cfg(…)] { return …; }` sibling in the same block: the
     code below it cannot run on the other platform, and it is the guard a
     reader would point at (used by the POSIX-only acceptance harness)

Deliberately NOT accepted — neither keeps the code building elsewhere
(1.1.19 review, finding 2: both used to count as guards):

  * a bare `cfg!(…)` on a nearby line with no block around the hit
  * an unrelated `#[cfg]` within a few lines

`#[cfg(test)]` / `#[cfg(feature = …)]` are not platform guards either:
test and feature builds still have to compile on every platform.

The input is the set of .rs files git tracks, so untracked local residue
(`.worktrees/`, `archive/`, `target/`) cannot change the verdict; a tree with
no .git falls back to a filesystem walk.

Usage: python3 platform-audit.py <dir>   → exit 0 clean / 1 unguarded
"""
import pathlib, re, subprocess, sys

API = re.compile(r"std::os::(unix|windows)|libc::|PermissionsExt|MetadataExt"
                 r"|from_mode\(|CommandExt"
                 r'|Command::new\("(sh|bash|zsh|open|osascript|xdg-open|cmd|cmd\.exe|powershell)"\)'
                 r'|"/bin/sh"')
CFG = re.compile(r"#\[cfg\((?![^\]]*\b(?:test|feature)\b)")
# The neutrality gate (scripts/verify-source-package.py, gate2) asks a different
# question: "is a macOS-only facility reachable from code that every platform
# compiles?" A non-default platform feature IS an acceptable guard for that
# question - a call inside cfg(feature = "platform-native") never enters a
# default build - which is why there is a second pattern here instead of a
# second copy of this whole analysis inside the other script.
CFG_FEATURE = re.compile(r"#\[cfg\((?![^\]]*\btest\b)")
# Any cfg at all. Used by the neutrality gate for one narrow question: a hit
# inside #[cfg(test)] does not ship, and a hit inside a non-default feature is
# not in a default build - so neither makes a package depend on a one-OS
# facility. (For the platform-API audit above, test is deliberately NOT a
# guard: test builds still have to compile on every platform.)
CFG_ANY = re.compile(r"#\[cfg\(")
ATTR = re.compile(r"^\s*#\[")
RETURN = re.compile(r"^\s*return\b")
TERMINATOR = (";", "}", "{")

def indent(s):
    return len(s) - len(s.lstrip())

def brace_events(lines):
    """Per line: the `{` / `}` characters that are really code."""
    events = [[] for _ in lines]
    state = None                       # None | "block" | "str"
    for li, s in enumerate(lines):
        i, n = 0, len(s)
        while i < n:
            c = s[i]
            if state == "block":
                if c == "*" and i + 1 < n and s[i + 1] == "/":
                    state, i = None, i + 2
                else:
                    i += 1
                continue
            if state == "str":
                if c == "\\":
                    i += 2
                elif c == '"':
                    state, i = None, i + 1
                else:
                    i += 1
                continue
            if c == "/" and i + 1 < n and s[i + 1] == "/":
                break                                      # line comment
            if c == "/" and i + 1 < n and s[i + 1] == "*":
                state, i = "block", i + 2
                continue
            if c == '"':
                state, i = "str", i + 1
                continue
            if c == "'":
                j = i + 1
                j += 2 if j < n and s[j] == "\\" else 1
                i = j + 1 if (j < n and s[j] == "'") else i + 1
                continue                                   # char literal / lifetime
            if c in "{}":
                events[li].append(c)
            i += 1
    return events

def scan(lines, events):
    """(stacks, in_cfg_arm) per line.

    stacks[i]      — line numbers whose `{` is still open at line i
    in_cfg_arm[i]  — the hit sits inside an arm selected by `cfg!(…)`
    """
    stacks, in_arm = [], []
    stack, flags = [], []              # flags[k]: this frame is a cfg! arm
    for i, s in enumerate(lines):
        stacks.append(list(stack))
        in_arm.append(any(flags))
        popped = None
        for ch in events[i]:
            if ch == "{":
                inherit = popped if ("else" in s and popped is not None) else False
                stack.append(i)
                flags.append("cfg!(" in s or bool(inherit))
                popped = None
            elif ch == "}" and stack:
                popped = flags.pop()
                stack.pop()
    return stacks, in_arm

def attrs_above(lines, i):
    """Attributes directly above line `i`; blanks and comments may sit between."""
    out, j = [], i - 1
    while j >= 0:
        s, t = lines[j], lines[j].strip()
        if not t or t.startswith("//"):
            j -= 1
            continue
        if ATTR.match(s):
            out.append(s)
            j -= 1
            continue
        break
    return out

def header_attrs(lines, k):
    """Attributes of the construct whose `{` sits on line `k`."""
    attrs, j, steps = [], k - 1, 0
    while j >= 0 and steps < 16:
        s, t = lines[j], lines[j].strip()
        if not t:
            break
        if ATTR.match(s):
            attrs.append(s)
        elif t.startswith("//"):
            pass
        elif t.endswith(TERMINATOR):
            break                                      # the previous construct ended
        j -= 1
        steps += 1
    return attrs

def brace_depth(events, k):
    """Blocks open just before line `k`."""
    d = 0
    for j in range(k):
        for ch in events[j]:
            d += 1 if ch == "{" else (-1 if ch == "}" else 0)
    return d

def block_end(events, k):
    """Index of the line that closes the block opened on line `k`."""
    depth = 0
    for j in range(k, len(events)):
        for ch in events[j]:
            if ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    return j
    return len(events) - 1

def same_line_cfg_arm(line, pos):
    """`if cfg!(…) { … }` on one line, with the hit inside an arm."""
    k = line.find("cfg!(")
    if k < 0:
        return False
    b = line.find("{", k)
    return 0 <= b < pos

def early_return_guard(lines, events, stack, i):
    """An earlier `#[cfg(…)] { return …; }` sibling in the same block."""
    if not stack:
        return False
    parent, depth = stack[-1], len(stack)
    for k in range(parent + 1, i):
        if brace_depth(events, k) != depth:
            continue                        # not a direct child of `parent`
        if not any(CFG.search(x) for x in header_attrs(lines, k)):
            continue
        end = block_end(events, k)
        if end >= i:
            continue                        # the hit is inside this block
        if any(RETURN.match(lines[j]) for j in range(k + 1, end + 1)):
            return True
    return False

def guarded(lines, events, stack, in_arm, i, pos=None, cfg=None):
    """Is the construct at line i (column pos) guarded by a cfg?"""
    cfg = cfg or CFG
    if pos is None:
        m = API.search(lines[i])
        pos = m.start() if m else 0
    if same_line_cfg_arm(lines[i], pos):
        return True
    if in_arm:
        return True
    if any(cfg.search(x) for x in attrs_above(lines, i)):
        return True
    for k in reversed(stack):                        # innermost block first
        if any(cfg.search(x) for x in header_attrs(lines, k)):
            return True
    return early_return_guard(lines, events, stack, i)


def scan_text(text, pattern=None, cfg=None):
    """(hits, unguarded) for one file's text.

    Public because scripts/verify-source-package.py has to run the SAME analysis
    over files inside a zip instead of on disk. A second implementation of "is
    this guarded" is how two gates come to disagree about the same tree.
    """
    pattern = pattern or API
    cfg = cfg or CFG
    lines = text.splitlines()
    events = brace_events(lines)
    stacks, in_arm = scan(lines, events)
    hits, bad = 0, []
    for i, line in enumerate(lines):
        if line.strip().startswith("//"):
            continue
        m = pattern.search(line)
        if not m:
            continue
        hits += 1
        if not guarded(lines, events, stacks[i], in_arm[i], i, m.start(), cfg):
            bad.append((i + 1, line.strip()[:100]))
    return hits, bad


def platform_gated_modules(texts):
    """Module names declared behind a platform cfg somewhere in the tree.

    A module-level guard is a guard: close-core/src/sandbox_seatbelt.rs contains
    no cfg of its own (it is pure profile-text generation that compiles
    everywhere), and is reached only through
    #[cfg(feature = "platform-native")] pub mod sandbox_seatbelt;
    """
    gated = set()
    for text in texts.values():
        lines = text.splitlines()
        for i, line in enumerate(lines):
            if " mod " not in line and not line.strip().startswith("mod "):
                continue
            if not line.rstrip().endswith(";"):
                continue
            name = line.split("mod ", 1)[1].split(";")[0].strip()
            if not name or not name.replace("_", "").isalnum():
                continue
            attrs = attrs_above(lines, i)
            if any(CFG_FEATURE.search(a) for a in attrs):
                gated.add(name)
    return gated

def git_listing_if_repo_root(root):
    """`git ls-files -z` for `root` ONLY when `root` is the top of a git tree.

    v3.1.1: `git -C <dir> ls-files` exits 0 with EMPTY output when <dir> is not
    tracked by an enclosing repository (an extracted source package inside a CI
    workspace, a fresh dist/ directory). Reading that as "git tracks no files
    here" made the gate report 0 hits and exit 0 for any directory of
    unguarded code. A directory that is not the repository root is audited by
    walking it, exactly like a source package without git.
    """
    try:
        top = subprocess.run(
            ["git", "-C", str(root), "rev-parse", "--show-toplevel"],
            check=True,
            capture_output=True,
            text=True,
        )
        if pathlib.Path(top.stdout.strip()).resolve() != pathlib.Path(root).resolve():
            return None
        return subprocess.run(
            ["git", "-C", str(root), "ls-files", "-z"],
            check=True,
            capture_output=True,
        )
    except (OSError, subprocess.CalledProcessError):
        return None


def rust_files(root):
    """Every .rs file git TRACKS, or a walk of the tree when there is no git.

    v3.0.6: same rule as map-check.py — the verdict must describe the
    repository, not this disk. `.worktrees/` is ignored, so a linked worktree
    another task left behind used to be audited as if it were part of this
    tree: the main checkout reported 2 unguarded hits inside
    `.worktrees/v306-fix-core/close-core/src/verify.rs`, while the very same
    commit audited in a worktree reported 0. Blacklisting `.worktrees` by name
    would fix only this instance — the criterion is "does git track it".
    """
    out = git_listing_if_repo_root(root)
    if out is not None:
        return [
            root / p
            for p in out.stdout.decode("utf-8", "replace").split("\0")
            if p.endswith(".rs")
        ]
    # A source package has no .git: walk, skipping the same build output the
    # tracked list would never contain.
    files = []
    for f in sorted(root.rglob("*.rs")):
        rel = f.relative_to(root).as_posix()
        if rel.startswith("archive/") or "/target/" in rel:
            continue
        files.append(f)
    return files


def main(root):
    bad, total = [], 0
    for f in rust_files(root):
        rel = f.relative_to(root).as_posix()
        try:
            text = f.read_text(errors="replace")
        except OSError:
            # Tracked in the index but deleted from the working tree: nothing
            # to scan, and a traceback would hide the real audit verdict.
            continue
        hits, unguarded = scan_text(text)
        total += hits
        bad.extend((rel, ln, txt) for ln, txt in unguarded)
    print(f"platform-related API hits: {total}   without cfg guard: {len(bad)}")
    for rel, ln, txt in bad:
        print(f"  {rel}:{ln}  {txt}")
    return 1 if bad else 0

if __name__ == "__main__":
    sys.exit(main(pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else ".")))
