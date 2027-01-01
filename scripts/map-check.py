#!/usr/bin/env python3
"""The AI entry map must describe the tree that actually exists.

A stale map is worse than no map: an agent goes looking for a file that was
deleted three releases ago, or believes a crate still owns something it handed
to another crate. This checker makes that failure loud.

It asserts four things about `AGENT_ATLAS.md`:

  1. every top-level directory git TRACKS is written as `name/` in the map
     (hidden dirs are skipped, except `.github/`; untracked local residue such
     as a personal `archive/` is ignored, so one commit gives one verdict);
  2. every workspace member parsed from the root `Cargo.toml` `members` array
     has a row in the map's `<!-- map:crates -->` table, and the table has no
     row for anything that is not a member;
  3. every tool name in `BUILTIN_TOOL_NAMES` appears in the
     `<!-- map:tools -->` table, and nothing else does;
  4. every repo path written in backticks in the map really exists.

Nothing here reads the network, writes a file, or needs a build. It is a
lexical check on purpose: it has to run in a fresh checkout in under a second.

A path counts as a repo path only when its first segment is an existing
top-level entry. That keeps relative spellings (`src/lib.rs`, `web/app.js`),
runtime locations (`~/.close-code`), templates (`<data>/trash`) and globs out
of the check instead of forcing an allowlist nobody maintains.

Usage: python3 map-check.py [repo-root]   -> exit 0 clean / 1 drift / 2 unreadable
"""
import pathlib
import re
import subprocess
import sys

ATLAS = "AGENT_ATLAS.md"
ROOT_MANIFEST = "Cargo.toml"
TOOLS_MOD = "close-core/src/tools/mod.rs"

# Directories that are build output or VCS state, never part of the tree a map
# should describe. Everything else must be named.
SKIP_DIRS = {"target", "node_modules", "dist", "release"}

# A backtick span containing any of these is not a plain repo path.
NOT_A_PATH = set("<>{}*$|()=:,~ \t")

# The inline-code delimiter, written as a code point so this file stays easy to
# patch with ordinary text tools.
BT = chr(96)


class Unreadable(Exception):
    """The map or a source of truth could not be parsed at all."""


def read(path):
    try:
        return path.read_text(encoding="utf-8")
    except OSError as exc:
        raise Unreadable(f"{path}: {exc}") from exc


def block(text, name):
    """The marked region the checker is allowed to parse."""
    head, tail = f"<!-- map:{name} -->", f"<!-- /map:{name} -->"
    start, end = text.find(head), text.find(tail)
    if start < 0 or end < 0 or end < start:
        raise Unreadable(f"{ATLAS}: missing {head} ... {tail}")
    return text[start + len(head) : end]


def rows(marked):
    """Table rows of a marked block, split into stripped cells."""
    out = []
    for line in marked.splitlines():
        line = line.strip()
        if not line.startswith("|"):
            continue
        cells = [c.strip().strip(BT) for c in line.strip("|").split("|")]
        if not cells:
            continue
        if set("".join(cells)) <= set("-: "):
            out and out.pop()             # the |---|---| separator: drop the header
            continue
        out.append(cells)
    return out


def toml_array(text, key):
    """Members of a top-level array of strings. Small on purpose: no toml dep."""
    match = re.search(rf"^{key}\s*=\s*\[(.*?)\]", text, re.S | re.M)
    if not match:
        raise Unreadable(f"{ROOT_MANIFEST}: no `{key}` array")
    body = re.sub(r"#[^\n]*", "", match.group(1))
    return [s.strip().strip("'\"") for s in body.split(",") if s.strip()]


def tool_names(text):
    """BUILTIN_TOOL_NAMES, with the declared length cross-checked."""
    match = re.search(
        r"pub const BUILTIN_TOOL_NAMES:\s*\[&str;\s*(\d+)\]\s*=\s*\[(.*?)\];",
        text,
        re.S,
    )
    if not match:
        raise Unreadable(f"{TOOLS_MOD}: BUILTIN_TOOL_NAMES not found")
    body = re.sub(r"//[^\n]*", "", match.group(2))
    names = re.findall(r'"([a-z0-9_]+)"', body)
    declared = int(match.group(1))
    if len(names) != declared:
        raise Unreadable(
            f"{TOOLS_MOD}: BUILTIN_TOOL_NAMES declares {declared} but holds {len(names)}"
        )
    return names


def git_listing_if_repo_root(root):
    """`git ls-files -z` for `root` ONLY when `root` is the top of a git tree.

    v3.1.1: `git -C <dir> ls-files` exits 0 with EMPTY output when <dir> is not
    tracked by an enclosing repository (an extracted package inside a CI
    workspace). That produced `top_level=[]`, silenced the top-level-directory
    and path-existence checks, and exited 0. Other directories fall back to the
    filesystem tree, exactly like a source package without git.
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


def tracked_paths(root):
    """Every path git tracks, or None when this tree is not a checkout.

    v3.0.6: the top-level list must describe the CODE, not this machine.
    `archive/` is in .gitignore and only exists where somebody kept a local
    copy, so a filesystem scan made the same script report 22 directories in a
    worktree and 23 in a main tree whose only difference was that local
    residue — exit 0 in one, exit 1 in the other, for the same commit.
    """
    out = git_listing_if_repo_root(root)
    if out is None:
        return None
    return [p for p in out.stdout.decode("utf-8", "replace").split("\0") if p]


def top_level(root):
    tracked = tracked_paths(root)
    if tracked is not None:
        names = sorted({p.split("/", 1)[0] for p in tracked if "/" in p})
        return [
            n
            for n in names
            if n not in SKIP_DIRS and (not n.startswith(".") or n == ".github")
        ]
    # A source package has no .git: fall back to the tree itself. The skip list
    # keeps this branch as close to the tracked one as it can be.
    names = []
    for entry in sorted(root.iterdir()):
        if not entry.is_dir():
            continue
        if entry.name in SKIP_DIRS:
            continue
        if entry.name.startswith(".") and entry.name != ".github":
            continue
        names.append(entry.name)
    return names


def path_spans(text):
    """Backtick spans that look like repo paths."""
    pattern = BT + "([^" + BT + "\n]+)" + BT
    for span in re.findall(pattern, text):
        raw = span.strip().rstrip(".,;:")
        if not raw or "/" not in raw:
            continue
        if any(ch in NOT_A_PATH for ch in raw):
            continue
        if raw.startswith("/") or "://" in raw:
            continue
        yield raw


def main(root):
    atlas_path = root / ATLAS
    text = read(atlas_path)
    members = toml_array(read(root / ROOT_MANIFEST), "members")
    builtin = tool_names(read(root / TOOLS_MOD))

    problems = []

    # 1. top-level directories
    dirs = top_level(root)
    missing_dirs = [d for d in dirs if f"`{d}/`" not in text]
    for name in missing_dirs:
        problems.append(f"top-level directory missing from the map: {name}/")

    # 2. crate table == workspace members
    mapped = [row[0] for row in rows(block(text, "crates")) if row and row[0]]
    missing_crates = [m for m in members if m not in mapped]
    unknown_crates = [m for m in mapped if m not in members]
    for name in missing_crates:
        problems.append(f"workspace member missing from the crate table: {name}")
    for name in unknown_crates:
        problems.append(f"crate table entry is not a workspace member: {name}")

    # 3. tool table == BUILTIN_TOOL_NAMES
    tool_rows = rows(block(text, "tools"))
    documented = []
    for row in tool_rows:
        if len(row) < 2:
            problems.append(f"tool table row is missing a column: {' | '.join(row)}")
            continue
        documented.extend(n for n in re.split(r"[\s,]+", row[1]) if n)
    missing_tools = [n for n in builtin if n not in documented]
    unknown_tools = [n for n in documented if n not in builtin]
    for name in missing_tools:
        problems.append(f"registered tool missing from the map: {name}")
    for name in unknown_tools:
        problems.append(f"tool named in the map is not in the registry: {name}")

    # 4. every repo path in the map exists.
    # v3.0.6: "known" decides whether a backtick span is a repo path, so it must
    # be the same set in every checkout — tracked entries only, not whatever this
    # disk happens to hold (an untracked `archive/` used to widen it).
    tracked = tracked_paths(root)
    if tracked is not None:
        known = {p.split("/", 1)[0] for p in tracked}
    else:
        known = {p.name for p in root.iterdir()}
    checked = 0
    for span in path_spans(text):
        head = span.split("/", 1)[0]
        if head not in known:
            continue                      # relative or invented: not a repo path
        checked += 1
        target = root / span.rstrip("/")
        if not target.exists():
            problems.append(f"map points at a path that does not exist: {span}")

    problems = list(dict.fromkeys(problems))   # one line per distinct drift

    print(f"top-level directories: {len(dirs)}   missing from map: {len(missing_dirs)}")
    print(f"workspace members: {len(members)}   crate table: {len(mapped)}   mismatches: {len(missing_crates) + len(unknown_crates)}")
    print(f"registered tools: {len(builtin)}   tool table: {len(documented)}   mismatches: {len(missing_tools) + len(unknown_tools)}")
    print(f"path references: {checked}   missing: {sum(1 for p in problems if p.startswith('map points at'))}")
    for line in problems:
        print(f"  {line}")
    return 1 if problems else 0


if __name__ == "__main__":
    target = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else ".")
    try:
        sys.exit(main(target))
    except Unreadable as exc:
        print(f"map-check: {exc}")
        sys.exit(2)
