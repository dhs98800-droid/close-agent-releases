#!/usr/bin/env python3
"""English-only gate: the repository carries no language but English.

Close Agent ships one built-in language, English. A third party may replace the
interface language by importing a dictionary that uses the same schema (see
docs/i18n.md), so the project does not need a second language in its own tree.

This gate enforces that:

  1. no self-authored file carries a character from a non-Latin writing system
     (CJK ideographs, kana, Hangul, Cyrillic, Greek, Arabic, Hebrew, Thai,
     Devanagari, ... ) nor a full-width form;
  2. the bilingual document layout is gone: no `*.zh.md`, no `*.i18n.yaml`;
  3. the built-in multi-language assets are gone: no `close-gui/web/i18n-*.js`
     overlay, and the locale manifest declares exactly one locale;
  4. the two built-in English dictionaries are plain ASCII and parse as a
     schema-v1 dictionary.

Third-party material (minified libraries, license texts) is excluded through
build/english-only-allowlist.txt; every excluded path must carry a reason.

Usage: python3 scripts/english-only-check.py [repo-root] [--json]
Exit: 0 clean, 1 problems found, 2 the gate itself could not run.
"""
import fnmatch
import json
import pathlib
import re
import subprocess
import sys

ALLOWLIST = pathlib.Path("build/english-only-allowlist.txt")

# Writing systems that are not Latin. Latin-1 punctuation and the box-drawing
# / arrow / math symbols the tool rows use are symbols, not language, so they
# stay allowed.
NON_LATIN_RANGES = (
    (0x0370, 0x03FF),    # Greek
    (0x0400, 0x04FF),    # Cyrillic
    (0x0590, 0x05FF),    # Hebrew
    (0x0600, 0x06FF),    # Arabic
    (0x0700, 0x074F),    # Syriac
    (0x0900, 0x097F),    # Devanagari
    (0x0B80, 0x0BFF),    # Tamil
    (0x0E00, 0x0E7F),    # Thai
    (0x1100, 0x11FF),    # Hangul jamo
    (0x2E80, 0x2FDF),    # CJK radicals / Kangxi
    (0x3000, 0x303F),    # CJK punctuation
    (0x3040, 0x30FF),    # Hiragana + Katakana
    (0x3130, 0x318F),    # Hangul compatibility jamo
    (0x3400, 0x4DBF),    # CJK extension A
    (0x4E00, 0x9FFF),    # CJK unified ideographs
    (0xA960, 0xA97F),    # Hangul jamo extended A
    (0xAC00, 0xD7AF),    # Hangul syllables
    (0xD7B0, 0xD7FF),    # Hangul jamo extended B
    (0xF900, 0xFAFF),    # CJK compatibility ideographs
    (0xFB00, 0xFB4F),    # Alphabetic presentation forms
    (0xFF01, 0xFF60),    # full-width forms
    (0xFFE0, 0xFFE6),    # full-width symbols
)

# A full-width form is a formatting artifact of a CJK keyboard; treat it as a
# language marker too.
FULLWIDTH = ((0xFF01, 0xFF60), (0xFFE0, 0xFFE6))

# Escaped non-Latin code points: Rust/JS `\u{XXXXX}` and JSON/JS/Python
# `\uXXXX`. A character hidden behind an escape is still a character in the
# shipped product, so the gate decodes them and applies the same ranges.
ESCAPE_PATTERNS = (
    re.compile(r"\\u\{([0-9a-fA-F]+)\}"),
    re.compile(r"\\u([0-9a-fA-F]{4})"),
)

TEXT_SUFFIXES = (
    ".rs", ".js", ".mjs", ".cjs", ".ts", ".tsx", ".jsx",
    ".py", ".sh", ".ps1", ".bash", ".zsh", ".fish",
    ".md", ".mdx", ".txt", ".rst", ".adoc",
    ".json", ".jsonl", ".yaml", ".yml", ".toml", ".ini", ".cfg", ".conf",
    ".html", ".htm", ".css", ".scss", ".xml", ".svg",
    ".snap", ".golden", ".csv", ".tsv", ".plist",
)

# Files that are allowed to carry a second language, with a reason.
ALLOWLIST_HEADER = """# =============================================================================
# English-only allowlist - the ratchet for scripts/english-only-check.py
# =============================================================================
#
# The project carries one built-in language: English. A third party can still
# change the interface language at runtime by importing a dictionary (schema v1,
# see docs/i18n.md), so nothing in this repository needs a second language.
#
# These entries are the ONLY files allowed to hold text that is not English.
# Each line is tab-separated:
#
#   <path-glob><TAB><reason>
#
# The list can only shrink: a path that no longer exists, or that no longer
# holds the offending text, makes the gate fail with "stale allowlist entry"
# so the waiver cannot outlive its reason.
#
# Only third-party material belongs here. Self-authored source, documentation,
# tests and scripts do NOT.
"""

# Third-party libraries and license texts.
DEFAULT_ALLOWLIST = """close-gui/web/hljs.common.min.js\tthird-party minified highlighter
close-gui/web/marked.min.js\tthird-party minified markdown renderer
close-gui/web/katex.min.js\tthird-party minified math renderer
close-gui/web/katex.min.css\tthird-party minified math renderer stylesheet
close-gui/web/katex-LICENSE.txt\tthird-party license text
close-app/licenses/*\tthird-party license texts
LICENSE\tproject license text
LICENSE-APACHE\tthird-party license text
LICENSE-MIT\tthird-party license text
"""


class Unreadable(Exception):
    pass


def is_non_latin(ch: str) -> bool:
    cp = ord(ch)
    for lo, hi in NON_LATIN_RANGES:
        if lo <= cp <= hi:
            return True
    return False


def is_fullwidth(ch: str) -> bool:
    cp = ord(ch)
    return any(lo <= cp <= hi for lo, hi in FULLWIDTH)


def load_allowlist(root: pathlib.Path):
    path = root / ALLOWLIST
    if not path.is_file():
        raise Unreadable("%s: allowlist file missing" % path)
    entries = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if "\t" in line:
            pattern, reason = line.split("\t", 1)
        else:
            pattern, reason = line, ""
        entries.append((pattern.strip(), reason.strip()))
    # An allowlist whose entries are all gone is a healthy state, not an
    # error: the file itself is the ratchet, its entries are the waivers.
    return entries


def allowed(rel: str, entries) -> bool:
    for pattern, _reason in entries:
        if fnmatch.fnmatch(rel, pattern):
            return True
    return False


def tracked_files(root: pathlib.Path):
    """The tracked files of the repository, or every file when git is absent."""
    try:
        out = subprocess.run(
            ["git", "-C", str(root), "ls-files", "-z"],
            capture_output=True,
            text=True,
            timeout=120,
        )
    except (OSError, subprocess.SubprocessError):
        out = None
    if out is not None and out.returncode == 0 and out.stdout:
        return [p for p in out.stdout.split("\0") if p]
    files = []
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        rel = path.relative_to(root).as_posix()
        if rel.startswith(".git/") or rel.startswith("target/"):
            continue
        files.append(rel)
    return files


def read_text(path: pathlib.Path):
    """The file's text, or None when it is not decodable text."""
    try:
        raw = path.read_bytes()
    except OSError:
        return None
    if b"\0" in raw:
        return None
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        return None


def scan_text(root: pathlib.Path, rel: str, entries):
    """Every non-Latin character in one file, as (line number, character)."""
    path = root / rel
    text = read_text(path)
    if text is None:
        return []
    hits = []
    for number, line in enumerate(text.splitlines(), start=1):
        for ch in line:
            if is_non_latin(ch) or is_fullwidth(ch):
                hits.append((number, ch))
    return hits


def escaped_hits(text):
    """Every escaped non-Latin code point in text, as (line number, escape)."""
    hits = []
    for number, line in enumerate(text.splitlines(), start=1):
        for pattern in ESCAPE_PATTERNS:
            for match in pattern.finditer(line):
                try:
                    code = int(match.group(1), 16)
                except ValueError:
                    continue
                if code > 0x10FFFF:
                    continue
                ch = chr(code)
                if is_non_latin(ch) or is_fullwidth(ch):
                    hits.append((number, match.group(0)))
    return hits


def scan_escapes(root: pathlib.Path, rel: str):
    text = read_text(root / rel)
    if text is None:
        return []
    return escaped_hits(text)


def check_bilingual_layout(root: pathlib.Path, files):
    problems = []
    for rel in files:
        base = rel.rsplit("/", 1)[-1]
        if base.endswith(".zh.md") or base.endswith(".i18n.yaml"):
            problems.append("%s: bilingual document leftover (the project is English only)" % rel)
    return problems


def check_builtin_locales(root: pathlib.Path, files):
    problems = []
    for rel in files:
        base = rel.rsplit("/", 1)[-1]
        if base.startswith("i18n-") and base.endswith(".js") and rel.startswith("close-gui/web/"):
            problems.append("%s: built-in locale overlay (the built-in language is English only)" % rel)
    manifest = root / "close-gui" / "i18n.manifest.json"
    if not manifest.is_file():
        problems.append("close-gui/i18n.manifest.json: manifest is missing")
        return problems
    try:
        data = json.loads(manifest.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        problems.append("close-gui/i18n.manifest.json: cannot parse: %s" % exc)
        return problems
    locales = data.get("locales") or []
    codes = [entry.get("code") for entry in locales]
    if codes != ["en"]:
        problems.append(
            "close-gui/i18n.manifest.json: declares locales %s, the built-in language is English only" % codes
        )
    built_in = data.get("built_in_locales")
    if built_in is not None and built_in != ["en"]:
        problems.append(
            "close-gui/i18n.manifest.json: built_in_locales %s, the built-in language is English only" % built_in
        )
    return problems


def check_english_dictionaries(root: pathlib.Path):
    """The two built-in dictionaries are ASCII and parse as schema v1."""
    problems = []
    for rel in ("close-gui/web/lang/en.json", "close-cli/src/i18n/en.json"):
        path = root / rel
        if not path.is_file():
            problems.append("%s: the built-in English dictionary is missing" % rel)
            continue
        raw = path.read_text(encoding="utf-8")
        if not raw.isascii():
            problems.append("%s: the built-in English dictionary must be plain ASCII" % rel)
        try:
            data = json.loads(raw)
        except ValueError as exc:
            problems.append("%s: cannot parse: %s" % rel, exc)
            continue
        if data.get("schema") != 1:
            problems.append("%s: schema must be 1, found %r" % (rel, data.get("schema")))
        if data.get("fallback") != "en":
            problems.append("%s: fallback must be \"en\", found %r" % (rel, data.get("fallback")))
        strings = data.get("strings")
        if not isinstance(strings, dict) or not strings:
            problems.append("%s: strings must be a non-empty object" % rel)
            continue
        for key, value in strings.items():
            if not isinstance(value, str) or not value.strip():
                problems.append("%s: key %r has no text" % (rel, key))
    return problems


def audit(root: pathlib.Path):
    entries = load_allowlist(root)
    files = tracked_files(root)
    problems = []
    offenders = {}
    for rel in files:
        if allowed(rel, entries):
            continue
        if pathlib.PurePosixPath(rel).suffix.lower() not in TEXT_SUFFIXES:
            continue
        hits = scan_text(root, rel, entries)
        escaped = scan_escapes(root, rel)
        if hits or escaped:
            offenders[rel] = hits + escaped
            if hits:
                lines = sorted({number for number, _ch in hits})
                sample = "".join(dict.fromkeys(ch for _n, ch in hits))
                problems.append(
                    "%s: %d non-English character(s) on line(s) %s: %s"
                    % (rel, len(hits), ",".join(str(n) for n in lines[:6]), sample[:40])
                )
            if escaped:
                lines = sorted({number for number, _e in escaped})
                sample = " ".join(dict.fromkeys(e for _n, e in escaped))
                problems.append(
                    "%s: %d escaped non-English code point(s) on line(s) %s: %s"
                    % (rel, len(escaped), ",".join(str(n) for n in lines[:6]), sample[:60])
                )
    problems.extend(check_bilingual_layout(root, files))
    problems.extend(check_builtin_locales(root, files))
    problems.extend(check_english_dictionaries(root))
    stale = []
    for pattern, reason in entries:
        if not reason:
            stale.append("%s: allowlist entry without a reason" % pattern)
            continue
        if "*" in pattern or "?" in pattern:
            continue
        path = root / pattern
        if not path.exists():
            stale.append("%s: stale allowlist entry, the file is gone (%s)" % (pattern, reason))
            continue
        text = read_text(path)
        if text is None:
            continue
        if not any(is_non_latin(ch) or is_fullwidth(ch) for ch in text) and not escaped_hits(text):
            stale.append(
                "%s: stale allowlist entry, the file no longer needs the waiver (%s)"
                % (pattern, reason)
            )
    problems.extend(stale)
    summary = {
        "files": len(files),
        "offenders": len(offenders),
        "allowlist": len(entries),
        "problems": len(problems),
    }
    return problems, summary


def main(argv):
    args = [a for a in argv[1:] if not a.startswith("--")]
    as_json = "--json" in argv
    root = pathlib.Path(args[0]).resolve() if args else pathlib.Path(__file__).resolve().parent.parent
    try:
        problems, summary = audit(root)
    except Unreadable as exc:
        sys.stderr.write("english-only-check: %s\n" % exc)
        return 2
    if as_json:
        print(json.dumps({"summary": summary, "problems": problems}, ensure_ascii=False, indent=2))
    else:
        print(
            "english-only: %d file(s) scanned, %d offender(s), %d problem(s)"
            % (summary["files"], summary["offenders"], summary["problems"])
        )
        for problem in problems[:80]:
            print("  - " + problem)
        if len(problems) > 80:
            print("  ... and %d more" % (len(problems) - 80))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
