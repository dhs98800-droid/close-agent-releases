#!/usr/bin/env python3
"""Bilingual documentation pairing gate (English / Chinese / .i18n.yaml).

Every in-scope document is a three-file pair in the same directory:

    foo.md          English (or the source language)
    foo.zh.md       Simplified Chinese
    foo.i18n.yaml   per-section consistency record

This is the same contract agent-runtime uses for its docs/ tree, reduced to
what a Rust/static site needs: no locale directories, no interleaved bilingual
files, and a machine-checked record that both sides say the same thing.

Checks:
  1. every in-scope *.md (not *.zh.md) has a .zh.md and a .i18n.yaml sibling;
  2. every *.zh.md under docs/ or benchmarks/ has an English sibling (no orphans);
  3. structure parity: identical heading level sequence, identical fenced code
     blocks (byte-for-byte), identical link targets in order;
  4. the consistency record matches the current hashes of every heading section.
     Hashing covers top-level blocks of the section except fenced code blocks
     (those must already be identical), so editing one language alone changes
     exactly one section line and --write makes the change reviewable.

Scope lives in docs/i18n/scope.txt (one glob per line, # comments allowed).
Usage: python3 scripts/i18n-docs-check.py [repo-root] [--write] [--json]
Exit: 0 clean, 1 drift, 2 unreadable.
"""
import fnmatch
import hashlib
import json
import pathlib
import re
import sys

SCOPE_FILE = pathlib.Path("docs/i18n/scope.txt")
HEADING = re.compile(r"^(#{1,6})\s+(.*?)\s*#*\s*$")
FENCE = re.compile(r"^\s*(\`{3,}|~{3,})(.*)$")
LINK = re.compile(r"\[[^\]]*\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
RECORD_LINE = re.compile(r"^(?:  )?(/.+):\s*$")


class Unreadable(Exception):
    pass


def _read(path):
    try:
        return path.read_text(encoding="utf-8")
    except OSError as exc:
        raise Unreadable(f"{path}: {exc}") from exc


def load_scope(root):
    path = root / SCOPE_FILE
    if not path.is_file():
        raise Unreadable(f"{path}: scope file missing")
    out = []
    for line in _read(path).splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            out.append(line)
    if not out:
        raise Unreadable(f"{path}: scope is empty")
    return out


def in_scope(rel, scope):
    r = rel.as_posix()
    for pat in scope:
        if fnmatch.fnmatch(r, pat):
            return True
        if pat.endswith("/") and r.startswith(pat):
            return True
    return False


def scope_files(root, scope):
    docs = []
    for path in sorted(root.rglob("*.md")):
        rel = path.relative_to(root)
        parts = rel.parts
        if any(p in (".git", "target", "node_modules", ".worktrees", "docs/evidence", "docs/v3", "docs/samples", "archive") for p in parts):
            continue
        if not in_scope(rel, scope):
            continue
        if rel.name.endswith(".zh.md"):
            continue
        docs.append(path)
    return docs


def split_sections(text):
    """Return [(heading_path, body_text)] plus (headings, fences, links)."""
    lines = text.splitlines()
    headings = []          # (level, title)
    fences = []            # raw fenced block incl. fence lines
    sections = [["", []]]  # [path, lines]
    counts = {}
    i = 0
    in_fence = False
    fence_marker = ""
    fence_buf = []
    body = []
    while i < len(lines):
        line = lines[i]
        fm = FENCE.match(line)
        if fm:
            marker = fm.group(1)[0]
            if not in_fence:
                in_fence = True
                fence_marker = marker * 3
                fence_buf = [line]
            else:
                if line.strip().startswith(marker * 3):
                    fence_buf.append(line)
                    fences.append("\n".join(fence_buf))
                    for b in fence_buf:
                        body.append(("code", b))
                    fence_buf = []
                    in_fence = False
                else:
                    fence_buf.append(line)
            i += 1
            continue
        if in_fence:
            fence_buf.append(line)
            i += 1
            continue
        hm = HEADING.match(line)
        if hm:
            level = len(hm.group(1))
            title = hm.group(2).strip()
            headings.append((level, title))
            slug = re.sub(r"[^a-z0-9]+", "-", title.lower()).strip("-") or "section"
            path = (sections[-1][0].rsplit("/", 1)[0] + "/" + slug) if sections[-1][0] else "/" + slug
            if not path.startswith("/"):
                path = "/" + path
            n = counts.get(path, 0) + 1
            counts[path] = n
            if n > 1:
                path = path + "~" + str(n)
            body = []
            sections.append([path, body])
            i += 1
            continue
        body.append(("text", line))
        i += 1
    if in_fence and fence_buf:
        fences.append("\n".join(fence_buf))
    # Normalise sections to [(path, blocks)] where blocks are text blocks only.
    norm = []
    for path, items in sections:
        blocks = []
        cur = []
        for kind, line in items:
            if kind == "code":
                # code blocks are required identical by fences[]; not hashed
                if cur:
                    blocks.append("\n".join(cur)); cur = []
                continue
            if line.strip() == "":
                if cur:
                    blocks.append("\n".join(cur)); cur = []
            else:
                cur.append(line.rstrip())
        if cur:
            blocks.append("\n".join(cur))
        if blocks:
            norm.append((path or "/", blocks))
    links = LINK.findall(text)
    return norm, headings, fences, links


def section_hashes(text):
    norm, _, _, _ = split_sections(text)
    out = {}
    for path, blocks in norm:
        h = hashlib.sha256("\n\n".join(blocks).encode("utf-8")).hexdigest()[:16]
        out[path] = h
    return out


def read_record(path):
    """Parse foo.i18n.yaml (also tolerates a JSON object)."""
    raw = _read(path)
    try:
        obj = json.loads(raw)
        if isinstance(obj, dict):
            return {k: (v.get("en", ""), v.get("zh", "")) for k, v in obj.items() if isinstance(v, dict)}
    except Exception:
        pass
    out = {}
    cur = None
    for line in raw.splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        m = RECORD_LINE.match(line)
        if m:
            cur = m.group(1)
            out[cur] = {"en": "", "zh": ""}
            continue
        if cur is not None:
            mm = re.match(r"^\s+(en|zh):\s*([0-9a-f]{16})\s*$", line)
            if mm:
                out[cur][mm.group(1)] = mm.group(2)
    return {k: (v["en"], v["zh"]) for k, v in out.items()}


def render_record(en_hashes, zh_hashes, sections_zh):
    # One entry per section that has content on either side. zh sections are
    # matched by their index path from the Chinese file (same heading order).
    keys = []
    for k in en_hashes:
        if k not in keys:
            keys.append(k)
    for k in zh_hashes:
        if k not in keys:
            keys.append(k)
    lines = ["# Consistency record for this bilingual pair (generated by scripts/i18n-docs-check.py --write).",
             "# One entry per heading section; en/zh are 16-hex hashes of the section's prose blocks."]
    for k in keys:
        lines.append(f"{k}:")
        lines.append(f"  en: {en_hashes.get(k, '0000000000000000')}")
        lines.append(f"  zh: {zh_hashes.get(k, '0000000000000000')}")
    return "\n".join(lines) + "\n"


def check_pair(en_path, problems, write=False):
    zh_path = en_path.with_name(en_path.name[:-3] + ".zh.md")
    rec_path = en_path.with_name(en_path.name[:-3] + ".i18n.yaml")
    rel = en_path
    if not zh_path.is_file():
        problems.append(f"{rel}: missing Chinese counterpart {zh_path.name}")
        return False
    en_text = _read(en_path)
    zh_text = _read(zh_path)
    en_norm, en_heads, en_fences, en_links = split_sections(en_text)
    zh_norm, zh_heads, zh_fences, zh_links = split_sections(zh_text)

    if [h[0] for h in en_heads] != [h[0] for h in zh_heads]:
        problems.append(f"{rel}: heading level sequence differs from {zh_path.name} "
                        f"(en {len(en_heads)} headings, zh {len(zh_heads)})")
    if len(en_fences) != len(zh_fences):
        problems.append(f"{rel}: {len(en_fences)} code fence(s) vs {len(zh_fences)} in zh")
    else:
        for i, (a, b) in enumerate(zip(en_fences, zh_fences)):
            if a.strip() != b.strip():
                problems.append(f"{rel}: code fence #{i + 1} differs from {zh_path.name}")
    if len(en_links) != len(zh_links):
        problems.append(f"{rel}: {len(en_links)} link target(s) vs {len(zh_links)} in zh")
    else:
        for i, (a, b) in enumerate(zip(en_links, zh_links)):
            if a != b:
                problems.append(f"{rel}: link #{i + 1} target {a!r} != {b!r} in zh")

    en_h = section_hashes(en_text)
    # Chinese sections are keyed by the English heading path: same heading
    # structure/order is required above, so index correspondence is well-defined.
    zh_norm_en_keys = {}
    if len(zh_norm) == len(en_norm):
        for (_, blocks), (en_path_key, _) in zip(zh_norm, en_norm):
            zh_norm_en_keys[en_path_key] = hashlib.sha256("\n\n".join(blocks).encode("utf-8")).hexdigest()[:16]
    else:
        # fall back to zh's own paths so drift is visible, not crashed
        zh_norm_en_keys = section_hashes(zh_text)

    if write:
        rec_path.write_text(render_record(en_h, zh_norm_en_keys, zh_norm), encoding="utf-8")
        return True
    if not rec_path.is_file():
        problems.append(f"{rel}: missing consistency record {rec_path.name} (run --write)")
        return False
    rec = read_record(rec_path)
    all_keys = set(en_h) | set(zh_norm_en_keys) | set(rec)
    for k in sorted(all_keys):
        want_en = en_h.get(k)
        want_zh = zh_norm_en_keys.get(k)
        got_en, got_zh = rec.get(k, (None, None))
        if want_en and got_en != want_en:
            problems.append(f"{rel}: section {k} en hash {got_en!r} != actual {want_en} (run --write)")
        if want_zh and got_zh != want_zh:
            problems.append(f"{rel}: section {k} zh hash {got_zh!r} != actual {want_zh} (run --write)")
        if (want_en or want_zh) and k not in rec:
            problems.append(f"{rel}: section {k} missing from {rec_path.name} (run --write)")
        if k in rec and not want_en and not want_zh:
            problems.append(f"{rel}: {rec_path.name} has stale section {k}")
    return True


def audit(root, write=False):
    root = pathlib.Path(root).resolve()
    scope = load_scope(root)
    problems = []
    docs = scope_files(root, scope)
    if not docs:
        raise Unreadable("scope matched no documents")
    for en_path in docs:
        check_pair(en_path, problems, write=write)
    # orphans: a *.zh.md without an English sibling anywhere under docs/ or benchmarks/
    for base in ("docs", "benchmarks"):
        d = root / base
        if not d.is_dir():
            continue
        for zh in sorted(d.rglob("*.zh.md")):
            rel = zh.relative_to(root)
            if any(p in ("evidence", "v3", "samples") for p in rel.parts):
                continue
            english = zh.with_name(zh.name[:-6] + ".md")
            if not english.is_file():
                problems.append(f"{rel}: orphan Chinese doc (no {english.name} sibling)")
    summary = {
        "pairs": len(docs),
        "zh_files": len(list((root / "docs").rglob("*.zh.md"))) + len(list((root / "benchmarks").rglob("*.zh.md"))) if (root / "docs").is_dir() else 0,
        "problems": len(problems),
        "write": write,
    }
    return problems, summary


def main(argv):
    args = [a for a in argv[1:] if not a.startswith("--")]
    write = "--write" in argv
    as_json = "--json" in argv
    root = pathlib.Path(args[0]).resolve() if args else pathlib.Path(__file__).resolve().parent.parent
    try:
        problems, summary = audit(root, write=write)
    except Unreadable as exc:
        sys.stderr.write(f"i18n-docs-check: {exc}\n")
        return 2
    if as_json:
        print(json.dumps({"summary": summary, "problems": problems}, ensure_ascii=False, indent=2))
    else:
        print(f"i18n docs: {summary['pairs']} pair(s), {summary['problems']} problem(s)"
              + (" (records written)" if write else ""))
        for p in problems[:80]:
            print("  - " + p)
        if len(problems) > 80:
            print(f"  … and {len(problems) - 80} more")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
