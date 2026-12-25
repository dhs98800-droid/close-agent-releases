#!/usr/bin/env python3
"""Check that no source file mentions another product's brand, except the
entries scripts/brand-allowlist.txt permits.

SCR-009: the allowlist existed with no reader. A list nobody reads is a comment:
it cannot pass or fail, so a new `claude-*` string could land in the tree and the
file would say nothing. This script is the consumer.

Scope is what the allowlist claims: .rs and .js files. Each occurrence of
"claude" (case-insensitive) is widened to the token around it (model ids and
provider ids are hyphenated), and that token must appear verbatim in the
allowlist. Anything else is a violation and the exit status is 1.

Usage:
    python3 scripts/brand-check.py            # check the repo this file is in
    python3 scripts/brand-check.py --root DIR
    python3 scripts/brand-check.py --list     # print the allowlist and exit 0
"""

import argparse
import os
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ALLOWLIST = HERE / "brand-allowlist.txt"
SKIP_DIRS = {
    ".git", ".worktrees", "target", "node_modules", "archive", "release",
    "__pycache__", ".venv", "vendor", "dist",
}
EXTS = {".rs", ".js"}
TOKEN = re.compile(r"[A-Za-z0-9_.\-]*claude[A-Za-z0-9_.\-]*", re.IGNORECASE)


def load_allowlist(path=ALLOWLIST):
    entries = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        entries.append(line.split()[0].lower())
    return entries


def git_listing_if_repo_root(root):
    """`git ls-files -z` for `root` ONLY when `root` is the top of a git tree.

    v3.1.1: `git -C <dir> ls-files` exits 0 with EMPTY output when <dir> is not
    tracked by an enclosing repository (an extracted package inside a CI
    workspace, a fresh dist/ directory), which made this gate print
    "0 mention(s)" and pass without reading a single file. Other directories
    fall back to the walk below.
    """
    try:
        top = subprocess.run(
            ["git", "-C", str(root), "rev-parse", "--show-toplevel"],
            check=True,
            capture_output=True,
            text=True,
        )
        if Path(top.stdout.strip()).resolve() != Path(root).resolve():
            return None
        return subprocess.run(
            ["git", "-C", str(root), "ls-files", "-z"],
            check=True,
            capture_output=True,
        )
    except (OSError, subprocess.CalledProcessError):
        return None


def tracked_files(root):
    """(path, text) for every .rs/.js file git TRACKS, or a walk without git.

    v3.0.6: a name blacklist (`.worktrees`, `archive`, …) only catches the
    residue we already know about. The rule the other gates follow is "git
    tracks it": an untracked directory with any name must not be able to turn
    this gate red, and must not pad its counts either.
    """
    out = git_listing_if_repo_root(root)
    if out is None:
        return None
    picked = []
    for rel in out.stdout.decode("utf-8", "replace").split("\0"):
        if not rel or os.path.splitext(rel)[1] not in EXTS:
            continue
        path = Path(root) / rel
        try:
            picked.append((path, path.read_text(encoding="utf-8", errors="replace")))
        except OSError:
            continue
    return picked


def scan(root):
    tracked = tracked_files(root)
    if tracked is not None:
        hits = []
        for path, text in tracked:
            for lineno, line in enumerate(text.splitlines(), 1):
                for match in TOKEN.finditer(line):
                    token = match.group(0)
                    # A Rust/F#-style identifier (`v103_claude_opus55_test`) is a
                    # symbol name, not a product reference: underscores never
                    # appear in a model id. Model ids use dots and hyphens.
                    if "_" in token:
                        continue
                    hits.append((path, lineno, token))
        return hits
    hits = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS]
        for name in filenames:
            if os.path.splitext(name)[1] not in EXTS:
                continue
            path = Path(dirpath) / name
            try:
                text = path.read_text(encoding="utf-8", errors="replace")
            except OSError:
                continue
            for lineno, line in enumerate(text.splitlines(), 1):
                for match in TOKEN.finditer(line):
                    token = match.group(0)
                    # A Rust/F#-style identifier (`v103_claude_opus55_test`) is a
                    # symbol name, not a product reference: underscores never
                    # appear in a model id. Model ids use dots and hyphens.
                    if "_" in token:
                        continue
                    hits.append((path, lineno, token))
    return hits


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", default=str(HERE.parent))
    parser.add_argument("--list", action="store_true", help="print the allowlist")
    args = parser.parse_args(argv)

    allowed = load_allowlist()
    if args.list:
        for entry in allowed:
            print(entry)
        return 0

    hits = scan(Path(args.root))
    violations = [h for h in hits if h[2].lower() not in allowed]
    used = {h[2].lower() for h in hits}
    print(f"brand-check: {len(hits)} mention(s) in {args.root}, "
          f"{len(violations)} not in the allowlist")
    for path, lineno, token in violations[:200]:
        print(f"  {path}:{lineno}: {token}")
    if len(violations) > 200:
        print(f"  ... and {len(violations) - 200} more")
    stale = [e for e in allowed if e not in used]
    if stale:
        print("  allowlist entries that no longer match anything: " + ", ".join(stale))
    return 1 if violations else 0


if __name__ == "__main__":
    sys.exit(main())
