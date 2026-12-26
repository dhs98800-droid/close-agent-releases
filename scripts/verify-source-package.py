#!/usr/bin/env python3
"""Verify that a Close Agent source ZIP is neutral and handoff-ready."""

import argparse
import importlib.util
import json
import re
import sys
import zipfile
from pathlib import Path, PurePosixPath


# v3.0.7: the first four bytes of a compiled image. A neutral source package
# contains no executable, and a name-based rule cannot see one without a suffix.
EXEC_MAGIC = {
    b"\x7fELF": "ELF",
    b"\xca\xfe\xba\xbe": "Mach-O universal",
    b"\xce\xfa\xed\xfe": "Mach-O 32",
    b"\xcf\xfa\xed\xfe": "Mach-O 64",
    b"\xfe\xed\xfa\xce": "Mach-O 32 BE",
    b"\xfe\xed\xfa\xcf": "Mach-O 64 BE",
}

# v3.0.10 P2: suffixes that are build output / third-party artifacts, never
# neutral source. The magic check only sees ELF/Mach-O/PE executables, so a
# small .tar.gz, .so or .msi with none of those magics slipped through the
# 8 MB size ceiling. No tracked source file in this repository uses these
# suffixes; the zero-byte resources/cli placeholders (only .exe today) stay
# exempt via cli_placeholder.
FORBIDDEN_ARTIFACT_SUFFIXES = (
    ".pem", ".key", ".pdb", ".dmg", ".exe", ".zip", ".log",
    ".so", ".dylib", ".a", ".o", ".tar", ".gz", ".tgz", ".msi", ".app",
)

# A PE image starts with the 64-byte DOS header ("MZ"); a real PE is larger
# (PE signature + COFF + optional header + section table). 64 bytes is the
# smallest size that can even hold the DOS header, so anything smaller is not
# a PE. The old >4096 threshold let a small PE through.
PE_MIN_BYTES = 64


def fail(problems, message):
    problems.append(message)


# =============================================================================
# Neutrality gates (v1.1.3, task D)
# =============================================================================
# Two invariants the source ZIP must keep, both of which have silently broken
# before:
#
#   gate1  a `#[cfg(target_os = "macos")]` item with no `#[cfg(not(...))]`
#          counterpart. That is how "builds on macOS, fails on Linux" gets in:
#          shared code calls a symbol that only exists on one platform.
#   gate2  a macOS-only sandbox mechanism (sandbox-exec / Seatbelt / SBPL)
#          REACHABLE FROM CODE THAT EVERY PLATFORM COMPILES. Same rule as
#          scripts/platform-audit.py's: a hit is fine when the item holding it is
#          behind a platform cfg or a non-default platform feature, or when the
#          whole file is a module declared that way. That is what "the package
#          depends on it" means; the WORD appearing anywhere was the old rule,
#          and it flagged comments and profile text that compile everywhere.
#
# What changed in v3.0.6, and why it is not a loosening:
#   * code: STRICTER. Every hit now needs a real cfg guard; before, one allowlist
#     line waived every hit in the file, including one added later.
#   * prose (.md/.toml/.json): no longer scanned. A sentence cannot stop a build;
#     scripts/doc-claims.py is the gate for sentences, and it scans them.
#   * gate2 takes NO allowlist entries. build/neutral-allowlist.txt accepted a
#     gate2 entry whose reason said "wait for the other branch to delete it" -
#     a gate granting itself an exception.
#
# gate1 is still ratcheted by build/neutral-allowlist.txt: entries are listed
# WITH a reason and the gate fails when one stops matching, so the list only
# shrinks. A silent allowlist is how a gate rots.

ALLOWLIST_PATH = "build/neutral-allowlist.txt"
GATE2_CODE_SUFFIXES = {".rs", ".sh", ".ps1", ".py"}
GATE2_PATTERN = re.compile(r"sandbox-exec|seatbelt|\bSBPL\b", re.IGNORECASE)

# scripts/platform-audit.py owns the brace-aware "is this item cfg-guarded"
# analysis. Import it instead of writing a second one: two implementations of
# that question is how a gate and an audit come to disagree about one tree.
_spec = importlib.util.spec_from_file_location(
    "platform_audit", Path(__file__).resolve().with_name("platform-audit.py"))
platform_audit = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(platform_audit)

MACOS_CFG = MACOS_CFG = re.compile(r'target_os\s*=\s*"macos"')
NOT_CALL = re.compile(r"\bnot\s*\(")
ITEM = re.compile(
    r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?"
    r"(?:extern\s+(?:\"C\"|\"Rust\")\s+)?"
    r"(fn|const|static|struct|enum|trait|mod|type|impl|let|use)\b"
)


def read_allowlist(zf, names, problems):
    """Parse build/neutral-allowlist.txt: `gate<TAB>path<TAB>subject<TAB>reason`."""
    entry = next((n for n in names if n.endswith("/" + ALLOWLIST_PATH)), None)
    if entry is None:
        fail(problems, f"missing {ALLOWLIST_PATH}: both neutrality gates need a ratchet list")
        return {}, {}
    allow1, allow2 = {}, {}
    for lineno, line in enumerate(zf.read(entry).decode("utf-8", errors="replace").splitlines(), 1):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        parts = line.split("\t")
        if len(parts) != 4:
            fail(problems, f"{ALLOWLIST_PATH}:{lineno}: expected gate<TAB>path<TAB>subject<TAB>reason")
            continue
        gate, path, subject, reason = (p.strip() for p in parts)
        if not reason:
            fail(problems, f"{ALLOWLIST_PATH}:{lineno}: an allowlist entry without a reason is how a gate rots")
            continue
        if gate == "gate1":
            allow1[(path, subject)] = reason
        elif gate == "gate2":
            # v3.0.6 (DOC-006): gate2 used to accept an entry whose reason said
            # "wait for the other branch to delete it", so the only way past the
            # gate was to promise somebody else would fix it - a gate granting
            # itself an exception, next to a header claiming "Empty on purpose".
            # v306-fix-edge's variant kept that door (it only asked the reason to
            # say which line would remove it). A gate that may be waived by a
            # promise is the defect DOC-006 names, so the stricter rule stands.
            fail(problems,
                 f"{ALLOWLIST_PATH}:{lineno}: gate2 takes no allowlist entries. A hit means "
                 f"a macOS-only sandbox mechanism is reachable from neutral code: guard it "
                 f"with a cfg, or narrow the rule in scripts/verify-source-package.py.")
        else:
            fail(problems, f"{ALLOWLIST_PATH}:{lineno}: unknown gate {gate!r}")
    return allow1, allow2


def attribute_block(lines, start):
    """Join an attribute that spans several lines, returning (text, next_index)."""
    text = lines[start]
    depth = text.count("(") - text.count(")")
    i = start
    while depth > 0 and i + 1 < len(lines):
        i += 1
        text += "\n" + lines[i]
        depth += lines[i].count("(") - lines[i].count(")")
    return text, i


def item_signature(line):
    """The name of the item a cfg attribute decorates.

    A bare block (`#[cfg(target_os = "macos")] { ... }`) has no name: those are
    deliberately NOT judged here. They are statements inside a function, where a
    missing fallthrough shows up as a compile error on the other platform — the
    compile check is the right tool, and guessing here produced false positives
    on `sandbox::command`, which legitimately falls through after its macOS block.
    """
    m = ITEM.match(line)
    if not m:
        return None
    kind = m.group(1)
    rest = line[m.end():].strip()
    if kind == "impl":
        return "impl " + rest.split("{")[0].strip()
    name = re.match(r"[A-Za-z_][A-Za-z0-9_]*", rest)
    if not name:
        return None
    return (kind + " " + name.group(0)) if kind != "fn" else name.group(0)


def _code_only(line):
    """Blank string/char literals and trailing comments.

    Brace counting only needs to survive the usual Rust: a "{" inside a string or
    a comment must not open a scope, and a lifetime (&'a str) must not look like a
    char literal.
    """
    out, i = [], 0
    while i < len(line):
        if line[i:i + 2] == "//":
            break
        c = line[i]
        if c == '"':
            out.append(" ")
            i += 1
            while i < len(line):
                if line[i] == "\\":
                    out.append("  ")
                    i += 2
                    continue
                out.append(" ")
                if line[i] == '"':
                    i += 1
                    break
                i += 1
            continue
        if c == "'" and i + 2 < len(line) and line[i + 2] == "'":
            out.append("   ")
            i += 3
            continue
        out.append(c)
        i += 1
    return "".join(out)


def _scope_name(line):
    """The name of the module/impl/trait/struct/function this line opens."""
    m = re.match(
        r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?(?:unsafe\s+)?(?:async\s+)?"
        r"(?:extern\s+\"C\"\s+)?(mod|impl|trait|struct|enum|fn)\b\s*"
        r"([A-Za-z_][A-Za-z0-9_]*)",
        line,
    )
    if not m:
        return None
    return f"{m.group(1)} {m.group(2)}"


def _line_context(lines):
    """Per line: the enclosing scope path, and whether it is inside cfg(test).

    SCR-002 fixed two holes here. The old scan truncated the whole file at the
    first #[cfg(test)], so every production item after an inline test helper went
    unjudged. And it paired arms by bare item name across the whole file, so a
    macOS-only fn in module A looked "paired" by a not(macos) fn in module B.
    This walks once with brace depth: it skips exactly the item a #[cfg(test)]
    attribute decorates and records the module/impl path each line sits in.
    """
    scopes, inside_test = [], set()
    stack = []  # (name, depth at which it opened)
    depth = 0
    skip_to = None  # depth to return to before judging again
    awaiting_item = False  # the cfg(test) attribute was seen, item not opened yet
    for idx, line in enumerate(lines):
        code = _code_only(line)
        scopes.append(tuple(name for name, _ in stack))
        opens, closes = code.count("{"), code.count("}")
        if skip_to is not None:
            inside_test.add(idx)
            depth += opens - closes
            if awaiting_item and (opens > closes or code.strip()):
                # The decorated item started here: its body, or a braceless
                # declaration (mod tests;).
                awaiting_item = False
                if opens <= closes:
                    skip_to = None
                    continue
            if not awaiting_item and depth <= skip_to:
                skip_to = None
            continue
        if line.strip().startswith("#[cfg(test)]"):
            inside_test.add(idx)
            skip_to = depth
            awaiting_item = True
            continue
        name = _scope_name(line)
        if name and opens > closes:
            stack.append((name, depth))
        depth += opens - closes
        while stack and depth <= stack[-1][1]:
            stack.pop()
    return scopes, inside_test

def check_macos_cfg_pairs(rel, text, allow1, used, problems):
    """gate1: every macOS-only item needs a not(macos) sibling in its own scope.

    Two scopes are deliberately NOT judged, because judging them would be a
    false positive rather than a finding:

    * "tests/" integration targets. "close-gui/tests/v13x_*.rs" drive the
      JavaScriptCore harness through a macOS-only "jsc" binary; every helper in
      them is #[cfg(target_os = "macos")] on purpose, and the other platforms are
      supposed to get an empty test binary, not an alternative code path.
    * items inside an inline #[cfg(test)] item, same reasoning. Only that item is
      skipped now; the rest of the file is still judged (SCR-002).
    """
    # v4.1.0 split: a module directory keeps its tests in `tests.rs`, declared
    # as `#[cfg(test)] mod tests;` by its parent `mod.rs`. That is the same
    # test-only scope as an inline `#[cfg(test)] mod tests` (skipped above):
    # macOS-only helpers there are never compiled into a neutral build.
    if PurePosixPath(rel).name == "tests.rs" and "/src/" in f"/{rel}":
        return []
    lines = text.splitlines()
    scopes, inside_test = _line_context(lines)
    arms, negated = [], set()
    i = 0
    while i < len(lines):
        s = lines[i].strip()
        if i in inside_test or not s.startswith("#[cfg("):
            i += 1
            continue
        attr, end = attribute_block(lines, i)
        is_mac = bool(MACOS_CFG.search(attr))
        is_neg = bool(NOT_CALL.search(attr))
        j = end + 1
        while j < len(lines):
            nxt = lines[j].strip()
            if not nxt or nxt.startswith("//") or nxt.startswith("#["):
                j += 1
                continue
            break
        sig = item_signature(lines[j]) if j < len(lines) else None
        scope = scopes[i]
        if sig and is_mac and not is_neg:
            arms.append((i + 1, sig, scope))
        if sig and is_neg and is_mac:
            negated.add((scope, sig))
        i = end + 1

    verdicts = []
    for lineno, sig, scope in arms:
        if (scope, sig) in negated:
            verdicts.append((rel, lineno, sig, "paired"))
            continue
        if (rel, sig) in allow1:
            used.add((rel, sig))
            verdicts.append((rel, lineno, sig, "allowlisted"))
            continue
        verdicts.append((rel, lineno, sig, "FAIL"))
        where = "::".join([*scope, sig]) if scope else sig
        fail(
            problems,
            f"gate1: {rel}:{lineno}: {where!r} is macOS-only and has no "
            f'#[cfg(not(target_os = "macos"))] counterpart in the same scope - '
            f"Linux/Windows builds will miss it (or fail to compile)",
        )
    return verdicts


def check_runtime_cfg_macro(rel, text, problems):
    """gate1b: `cfg!(target_os = "macos")` must be part of a wider condition."""
    for m in re.finditer(r"cfg!\s*\(", text):
        expr = text[m.end(): m.end() + 400]
        close = expr.find(")")
        if close != -1:
            expr = expr[:close]
        if not MACOS_CFG.search(expr):
            continue
        if re.search(r"\b(?:any|not)\s*\(", expr) or "windows" in expr:
            continue
        lineno = text.count("\n", 0, m.start()) + 1
        fail(
            problems,
            f"gate1: {rel}:{lineno}: cfg!(target_os = \"macos\") must be part of an "
            f"any(...)/not(...) test, or the other platforms get no branch at all",
        )


def check_legacy_sandbox(rel, text, gated_modules, problems):
    """gate2: no macOS-only sandbox mechanism reachable from neutral code.

    v306-fix-edge proposed a PER-HIT allowlist (SCR-002: one reviewed mention
    must not make a neighbouring one safe). That mechanism is not merged here
    because DOC-006 removed the gate2 allowlist outright — there is no gate2
    entry left for it to key on, and a stricter rule subsumes a looser one. The
    call site passes gated_modules, not allow2.

    Rust: reuse platform-audit.py's guard analysis with a cfg vocabulary that
    also accepts a non-default platform feature (a call inside
    cfg(feature = "platform-native") never enters a default build), plus a
    module-level guard, because close-core/src/sandbox_seatbelt.rs is pure text
    generation that compiles everywhere and is reached only through a gated
    mod declaration.

    Shell / PowerShell / Python: no cfg exists to reason about, so any hit that
    is not a comment is a violation.
    """
    suffix = PurePosixPath(rel).suffix
    # Split-out test module (see check_macos_cfg_pairs): `tests.rs` is only
    # compiled under `#[cfg(test)]`, exactly like an inline test module, which
    # the CFG_ANY guard analysis already treats as not shipped.
    if PurePosixPath(rel).name == "tests.rs" and "/src/" in f"/{rel}":
        return 0
    if suffix == ".rs":
        hits, unguarded = platform_audit.scan_text(
            text, GATE2_PATTERN, platform_audit.CFG_ANY)
        if PurePosixPath(rel).stem in gated_modules:
            return hits
        for lineno, line in unguarded:
            fail(
                problems,
                f"gate2: {rel}:{lineno}: a macOS-only sandbox mechanism is reachable from "
                f"code every platform compiles (no cfg guard on the item or the module).\n"
                f"     {line}",
            )
        return hits

    hits = 0
    for lineno, line in enumerate(text.splitlines(), 1):
        stripped = line.strip()
        if stripped.startswith("#") or stripped.startswith("//"):
            continue
        m = GATE2_PATTERN.search(line)
        if not m:
            continue
        hits += 1
        fail(
            problems,
            f"gate2: {rel}:{lineno}: {m.group(0)!r} is a macOS-only sandbox mechanism used "
            f"from a {suffix} script, which no cfg can guard.\n     {stripped[:100]}",
        )
    return hits


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("zip", help="Source ZIP to inspect")
    parser.add_argument("--json", dest="json_path", help="Write evidence JSON")
    parser.add_argument(
        "--verbose",
        action="store_true",
        help="print every gate1 verdict (paired / allowlisted) so a reviewer can "
             "see WHAT was judged, not only that nothing failed",
    )
    args = parser.parse_args()
    archive = Path(args.zip).resolve()
    problems = []
    with zipfile.ZipFile(archive) as zf:
        names = [name for name in zf.namelist() if not name.endswith("/")]
        # v1.0.106: non-ASCII entry names MUST carry the UTF-8 general-purpose
        # flag, or they extract as mojibake on Windows/Linux. macOS `zip` does
        # not set it; the packaging script writes the archive itself.
        for info in zf.infolist():
            try:
                info.filename.encode("ascii")
            except UnicodeEncodeError:
                if not info.flag_bits & 0x800:
                    fail(problems, f"non-ASCII entry without the UTF-8 flag: {info.filename}")
        roots = {PurePosixPath(name).parts[0] for name in names}
        if len(roots) != 1:
            fail(problems, f"expected one top-level directory, got {sorted(roots)}")
            root = ""
        else:
            root = next(iter(roots))
        forbidden = [
            "/target/", "/.git/", "/docs/evidence/", "/build/.cache/",
            "/.env", "/node_modules/",
        ]
        for name in names:
            normalized = "/" + name
            if any(token in normalized for token in forbidden):
                fail(problems, f"forbidden build/secret artifact: {name}")
            cli_placeholder = "/close-app/resources/cli/" in normalized and zf.getinfo(name).file_size == 0
            if name.endswith(FORBIDDEN_ARTIFACT_SUFFIXES) and not cli_placeholder:
                fail(problems, f"forbidden binary/log artifact: {name}")
            # v3.0.7: an extension is not a property of an executable. A compiled
            # helper with no suffix (tests/ui/wkcheck, built by run_acceptance.sh
            # and gitignored) shipped in the 3.0.7 zip and passed every rule above
            # because nothing looked at the bytes. Read the magic instead.
            if zf.getinfo(name).file_size > 0:
                with zf.open(name) as fh:
                    head = fh.read(8)
                kind = EXEC_MAGIC.get(head[:4])
                if kind is None and head[:2] == b"MZ" and zf.getinfo(name).file_size >= PE_MIN_BYTES:
                    kind = "PE"
                if kind:
                    fail(problems, f"executable image in neutral source ({kind}): {name}")
            if "/close-app/resources/platforms/" in normalized and not name.endswith(".md"):
                fail(problems, f"platform payload leaked into neutral source: {name}")
            # v1.0.130: the other staged resource dirs must be placeholders too.
            # A 78 MB CPython or a compiled CLI slipping in is exactly how a
            # "neutral" zip stops being neutral.
            if "/close-app/resources/python/" in normalized and not name.endswith(".md"):
                fail(problems, f"python payload leaked into neutral source: {name}")
            if "/close-app/resources/tokenizers/" in normalized and not name.endswith(".md"):
                fail(problems, f"tokenizer payload leaked into neutral source: {name}")
            if "/close-app/resources/cli/" in normalized and not name.endswith(".md") and not name.endswith(".txt"):
                if zf.getinfo(name).file_size != 0:
                    fail(problems, f"compiled CLI leaked into neutral source: {name}")
            # A neutral source tree has no single multi-megabyte entry. This
            # catches any future payload that dodges the path checks above.
            if zf.getinfo(name).file_size > 8 * 1024 * 1024:
                fail(problems, f"oversized entry in neutral source ({zf.getinfo(name).file_size} B): {name}")

        manifest_name = f"{root}/build/runtime-manifest.toml"
        try:
            manifest = zf.read(manifest_name).decode("utf-8")
        except KeyError:
            manifest = ""
            fail(problems, f"missing {manifest_name}")
        sources = re.findall(r"^source\s*=\s*\"([^\"]*)\"", manifest, re.MULTILINE)
        if not sources:
            fail(problems, "no runtime sources found in manifest")
        for source in sources:
            if source not in {"FILL-ME", "bundled"}:
                fail(problems, f"non-neutral manifest source: {source}")
        if "FILL-ME" not in sources:
            fail(problems, "manifest has no FILL-ME dependency markers for the next maintainer")

        for lock_name in [name for name in names if "/build/runtime-lock/" in name and name.endswith(".json")]:
            lock = json.loads(zf.read(lock_name))
            for resource in lock.get("resources", []):
                if resource.get("url") or resource.get("sha256"):
                    fail(problems, f"resolved dependency leaked into neutral lock {lock_name}: {resource.get('name')}")

        # ---- neutrality gates (see the block of helpers above) --------------
        allow1, allow2 = read_allowlist(zf, names, problems)
        used1 = set()
        # Gate2 needs the whole tree before it can judge one file: a module-level
        # cfg guard lives in the declaring file, not in the module.
        rs_texts = {}
        for _name in names:
            if not _name.endswith(".rs"):
                continue
            _rel = _name[len(root) + 1:] if root and _name.startswith(root + "/") else _name
            rs_texts[_rel] = zf.read(_name).decode("utf-8", errors="replace")
        gated_modules = platform_audit.platform_gated_modules(rs_texts)
        gate1_evidence = []
        gate2_hits = 0
        for name in names:
            path = PurePosixPath(name)
            # The verifier necessarily contains the patterns it looks for, and so
            # does platform-audit.py - it now hosts the shared "is this guarded"
            # analysis that gate2 calls, so its docstring names the mechanism.
            if name.endswith("scripts/verify-source-package.py") or name.endswith(ALLOWLIST_PATH):
                continue
            if name.endswith("scripts/platform-audit.py"):
                continue
            # Allowlist keys are repo-relative; the archive adds one top-level dir
            # whose name carries the version, so keying on the full path would make
            # every allowlist entry stale at the next release.
            rel = name[len(root) + 1:] if root and name.startswith(root + "/") else name
            text = None
            if path.suffix == ".rs":
                text = zf.read(name).decode("utf-8", errors="replace")
                # An integration-test target is per-platform by construction: an
                # empty binary off macOS is the expected outcome, not a finding.
                if "/tests/" not in "/" + rel:
                    gate1_evidence += check_macos_cfg_pairs(rel, text, allow1, used1, problems)
                    check_runtime_cfg_macro(rel, text, problems)
            if path.suffix in GATE2_CODE_SUFFIXES:
                if text is None:
                    text = zf.read(name).decode("utf-8", errors="replace")
                gate2_hits += check_legacy_sandbox(rel, text, gated_modules, problems)

        # The ratchet only turns one way: an allowlisted pair that no longer
        # exists must be deleted, or the list slowly turns into a second, weaker
        # copy of the rule it is supposed to bound.
        for (path, subject) in sorted(allow1):
            if (path, subject) not in used1:
                fail(problems, f"{ALLOWLIST_PATH}: gate1 entry {path} / {subject} no longer matches anything — delete it")
        for path in sorted(allow2):
            if True:  # read_allowlist refuses every gate2 line; see the message
                fail(problems, f"{ALLOWLIST_PATH}: gate2 entry {path} no longer matches anything — delete it")

        text_suffixes = {".rs", ".js", ".html", ".css", ".toml", ".json", ".md", ".sh", ".py", ".ps1"}
        for name in names:
            if PurePosixPath(name).suffix not in text_suffixes:
                continue
            # This verifier necessarily contains the patterns it looks for.
            if name.endswith("scripts/verify-source-package.py"):
                continue
            text = zf.read(name).decode("utf-8", errors="replace")
            personal_pattern = re.compile(r"(?:/Users/|/home/)([^/\s]+)")
            placeholders = {
                "me", "x", "user", "example", "test", "demo", "foo", "bar",
                "<name>", "<user>", "<someone>", "yourname", "username",
            }
            for match in personal_pattern.finditer(text):
                if match.group(1) not in placeholders:
                    fail(problems, f"personal absolute path found in {name}: {match.group(0)}")

    # v4.5.0: public documentation inside the source archive must be English
    # and free of competitor/vendor names. Runtime UI localization resources are
    # not documentation and are excluded from this scan.
    CJK = re.compile(r"[\u3400-\u9fff]")
    BRAND = re.compile(r"Anthropic|Claude|OpenAI|Gemini|DeepSeek|Qwen|Kimi|GLM|Codex", re.I)
    doc_count = 0
    with zipfile.ZipFile(archive) as zf_docs:
        for name in names:
            if not name.endswith(".md"):
                continue
            rel = name.split("/", 1)[1] if root else name
            if rel.startswith("close-gui/web/"):
                continue
            text = zf_docs.read(name).decode("utf-8", errors="replace")
            doc_count += 1
            if CJK.search(text):
                fail(problems, f"non-English text in public source doc: {name}")
            m = BRAND.search(text)
            if m:
                fail(problems, f"vendor/competitor name in public source doc: {name}: {m.group(0)}")

    gate1_arms = len(gate1_evidence)
    report = {
        "archive": str(archive),
        "top_level": root,
        "manifest_source_count": len(sources),
        "fill_me_count": sources.count("FILL-ME"),
        "gate1_macos_cfg_arms": gate1_arms,
        "gate1_verdicts": [
            {"path": p, "line": n, "item": s, "verdict": v}
            for (p, n, s, v) in gate1_evidence
        ],
        "gate1_allowlisted": len(allow1),
        "gate2_legacy_sandbox_hits": gate2_hits,
        "gate2_allowlisted": 0,
        "public_docs_scanned": doc_count,
        "problems": problems,
        "passed": not problems,
    }
    if args.json_path:
        destination = Path(args.json_path).resolve()
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    if args.verbose:
        print("gate1 verdicts:")
        for (p, n, s, v) in gate1_evidence:
            print(f"  {v:<11} {p}:{n}  {s}")
    if problems:
        for problem in problems:
            print(f"FAIL: {problem}", file=sys.stderr)
        raise SystemExit(1)
    print(
        f"PASS: neutral source archive {archive.name}; {sources.count('FILL-ME')} dependency "
        f"fill-in points; gate1 {gate1_arms} macOS-only cfg arm(s) ({len(allow1)} allowlisted); "
        f"gate2 {gate2_hits} legacy sandbox hit(s) ({len(allow2)} allowlisted)"
    )


if __name__ == "__main__":
    main()
