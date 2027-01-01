#!/usr/bin/env python3
"""Fail when a documented claim contradicts the code it describes.

WHY THIS EXISTS
    3.0.5 shipped an INSTALL page saying "only macOS has a real sandbox" while
    close-core/Cargo.toml declares default = [] and the macOS kernel backend
    sits behind the platform-native feature: the DEFAULT build has no kernel
    sandbox on ANY platform. The same tree shipped a README line saying the DMG
    carries Ollama, months after the bundled engine was removed. Both sentences
    were true when written, and nothing failed when they stopped being true.

    A doc can always drift again, so this script derives each claim's truth from
    the code instead of from a copy of the sentence. Three checks:

    A. sandbox-default-feature
           Source of truth: [features] default in close-core/Cargo.toml,
           cross-read with close-core/src/sandbox.rs.
           If platform-native is NOT in the default set:
             * no Markdown file in this repo may claim a real/kernel sandbox on
               macOS (that sentence is false), UNLESS the very same claim
               carries a correction within +-3 lines ("2026-12-13 correction: ...") --
               the repo's way of retiring a stale sentence without rewriting
               history;
             * README.md and docs/v3/INSTALL.md must each contain one paragraph
               that says, in words, "default build = in-process policy only".
           If the feature IS default-on, both assertions invert: the docs may no
           longer say a default build is policy-only, and they must name the
           feature. So editing either side alone turns this red -- which is the
           whole point.

    B. bundled-runtime-resources
           Source of truth: the dest = "..." values in
           build/runtime-manifest.toml (the only way a payload reaches a
           bundle), what really exists under close-app/resources/, and the
           resources/<dir>/ keys of close-app/tauri.conf.json.
           A doc may only claim "the installer/DMG ships X" when X is in that
           set. Today ollama is in none of the three, so "the DMG ships ...
           Ollama" fails (it did, before this script existed).
           The reverse is checked too: every bundle.resources directory must be
           explainable by a manifest dest or a real directory, so a re-added
           resources/ollama/ reference cannot slip in.

    D. payload-directory
           Source of truth: the same set as B. A doc that names a payload
           directory - resources/<dir>/ - claims that directory exists in the
           bundle. It may only do that when <dir> is a manifest dest, a real
           directory under close-app/resources/, or a resources/<dir>/ key of
           close-app/tauri.conf.json. This is the check the Ollama contradiction
           needed: DEPENDENCIES.md listed resources/ollama/ollama.exe in a table
           and PACKAGING.md listed resources/ollama/ as an empty
           placeholder, while build/README.md said the directory must not exist.
           All three were "documentation", so nothing compared them with the
           staging manifest.

    C. install-doc-version
           A concrete Close-Agent-<x.y.z>-... in docs/v3/INSTALL.md must equal
           [workspace.package] version in the root Cargo.toml. Write
           Close-Agent-<ver>-... to stay version-agnostic; hardcode a version
           and a later bump turns this red (which is the point: the install page
           claimed 3.0.0 while the tree was on 3.0.5).

Raw-line evidence for a review lives in docs/evidence/ (see doc-claims-*.log).
Exit 0 = every claim still matches the code; 1 = at least one drifted, with
file:line for each.

Usage: python3 doc-claims.py [repo-root]      (default: the script's parent)
"""
import pathlib
import re
import subprocess
import sys

# --------------------------------------------------------------------------
# A. sandbox: the claim, and the correction marker that may retire it
# --------------------------------------------------------------------------
# Sentences that assert a macOS-only kernel sandbox. Every one of these is
# FALSE whenever platform-native is not a default feature.
KERNEL_CLAIM = [
    re.compile(r"only\s+macOS\s+(has|have)", re.I),
    re.compile(r"macOS\s+(has|have)\s+(real|kernel)", re.I),
    re.compile(r"\bonly macOS has\b", re.I),
    re.compile(r"\bmacOS (?:is the only platform with|has) (?:a )?(?:real|kernel) sandbox", re.I),
    re.compile(r"macOS[^\n]{0,20}(real|kernel)[- ]level sandbox", re.I),
]
# A claim is tolerated when the same statement is explicitly retired next to it.
# "correction" is the repo's convention (the correction section in
# docs/v3/STATUS-18.md); notes say "contradicts" / "correction".
CORRECTION = re.compile(r"correction|does not hold|does not match the code|contradict", re.I)
CORRECTION_WINDOW = 3

# The truth the docs must state when the feature is off, and when it is on.
POLICY_ONLY = re.compile(
    r"(?:default build)[\s\S]{0,400}?(?:policy-only|policy only|policyonly|path allowlist)"
    r"|(?:policy-only|policy only|policyonly|path allowlist)[\s\S]{0,400}?(?:default build)",
    re.I,
)
# When the feature IS default-on, the policy-only sentence becomes the false one,
# so the assertion is not "say it" but "no longer say it" (plus name the feature,
# so a page that forgot about the backend altogether is still a finding).
FEATURE_NAMED = re.compile(r"platform-native", re.I)
# Docs that must carry the sentence in BOTH directions: the public front door.
SANDBOX_MUST_STATE = ["README.md", "docs/v3/INSTALL.md"]

# --------------------------------------------------------------------------
# B. bundled runtime payloads
# --------------------------------------------------------------------------
# Each payload a doc may talk about: the words it may use, and the resource
# directory that has to exist for the claim to be true. ollama maps to a
# directory nothing stages any more, so an affirmative sentence about it fails.
PAYLOAD = {
    "ollama": (r"ollama", "ollama"),
    "python": (r"\bpython\b", "python"),
    "webview2": (r"webview2", "webview2"),
    "tokenizer": (r"tokenizer|vocabulary|word list", "tokenizers"),
    "close-cli/close-mcp": (r"close-cli|close-mcp", "cli"),
}
# A sentence ships something only when it uses one of these verbs. Keep the list
# to strong delivery verbs: "bundle" as a NOUN ("the Windows bundle lost the
# tokenizer") must not look like a claim, or every changelog line matches.
BUNDLE_VERB = re.compile(r"\bships?\b|\bshipped\b|\bbundled\b|\bincludes\b", re.I)
# ... and it is not a sentence that retired the claim or describes the past.
BUNDLE_ESCAPE = re.compile(
    r"no longer|not |never|removed|dropped|used to|absent|nothing|without|correction|history",
    re.I,
)
# Docs that describe the CURRENT bundle (changelogs are dated historical
# records and are not scanned; they retire old claims with a correction note).
BUNDLE_DOCS = [
    "README.md",
    "docs/v3/INSTALL.md",
    "BUILD.md",
    "build/README.md",
    "scripts/README.md",
    "close-app/README.md",
    "close-app/resources/README.md",
    # v3.0.6 (DOC-001): these two described the ZIP contents and the Windows
    # bundle, and neither was in any doc check - so the Ollama contradiction
    # lived in them unnoticed while build/README.md said the opposite.
    "docs/DEPENDENCIES.md",
    "PACKAGING.md",
    # v3.0.6 (P1-89 follow-up): the fill-in guide still listed ollama as a
    # REQUIRED dependency and taught how to download it, while build/README.md
    # said the directory must not exist. It was not scanned either.
    "FILL-IN-GUIDE.md",
]

# --------------------------------------------------------------------------
# D. payload directories a doc may name
# --------------------------------------------------------------------------
# A doc that writes resources/<dir>/ claims that directory ships. The claim is
# true only for a stager output: a manifest dest, a real directory under
# close-app/resources/, or a bundle.resources key/value of tauri.conf.json.
PAYLOAD_PATH = re.compile(r"(?:close-app/)?resources/([A-Za-z0-9_.\-]+)/")

# --------------------------------------------------------------------------
# C. the install page's file name
# --------------------------------------------------------------------------
INSTALL_DOC = "docs/v3/INSTALL.md"
CONCRETE_DMG = re.compile(r"Close-Agent-(\d+\.\d+\.\d+)")

# --------------------------------------------------------------------------
# E. living user docs: version scope, old brand names, search claim
# --------------------------------------------------------------------------
# The public docs a new user actually reads. They must describe the version
# family the tree is on (3.1.x is accepted so a pending version bump does not
# create churn, but the major.minor is derived from the workspace version), may
# never call the project by the retired name, and must not carry stale release
# markers that used to sit at the top of README/USER_MANUAL.
USER_DOCS = ["README.md", "docs/USER_MANUAL.md", "docs/CAPABILITY-MATRIX.md"]
RETIRED_NAME = re.compile(r"close-pure", re.I)
STALE_DOC_MARKERS = [
    re.compile(r"v1\.1\.8 Release"),
    re.compile(r"Version\*\*:\s*v1\.0\.7"),
    re.compile(r"Close-Agent-v1\.0\."),
    re.compile(r"Close Agent 1\.3\.5"),
    re.compile(r"3\.0 preview"),
    re.compile(r"# Capability coverage — what we actually have \(1\.\d+\.\d+\)"),
]
SEARCH_CLAIM = re.compile(r"full[- ]text (?:history |message )?search[^\n]{0,60}\bimplemented\b", re.I)


def workspace_version(root):
    text = read(root / "Cargo.toml")
    table = re.search(r"^\[workspace\.package\]\s*$(.*?)(?=^\[|\Z)", text, re.M | re.S)
    m = re.search(r'^\s*version\s*=\s*"([^"]+)"', table.group(1), re.M) if table else None
    return m.group(1) if m else "?"


def search_sessions_is_title_only(root):
    """Derive whether the user-facing search currently matches only titles.

    Source of truth: close-gui/src/db.rs. Since G08 the user-facing entry is
    `pub fn search_all`, which queries `message_fts` for message content as well
    as titles. Only when that unified search is absent or does not touch
    `message_fts` does the legacy title-only `search_sessions` path describe
    the product; the parity row must then stay Partial/Missing.
    """
    path = root / "close-gui/src/db.rs"
    if not path.exists():
        return None
    text = read(path)
    m_all = re.search(r"pub fn search_all\b[\s\S]*?\n    \}", text)
    if m_all and "message_fts" in m_all.group(0).lower():
        return False
    m = re.search(r"pub fn search_sessions\b[\s\S]*?\n    \}", text)
    if not m:
        return None
    body = m.group(0)
    return ("title like" in body.lower()) and ("message_fts" not in body.lower())


def check_user_docs(root, problems):
    version = workspace_version(root)
    parts = version.split(".")
    major_minor = ".".join(parts[:2]) if len(parts) >= 2 else version
    version_ok = re.compile(re.escape(major_minor) + r"\.(?:x|\d+)")
    title_only = search_sessions_is_title_only(root)
    checked = 0
    for rel in USER_DOCS:
        path = root / rel
        if not path.exists():
            problems.append("E: %s is missing -- the living user docs must describe this build" % rel)
            continue
        checked += 1
        text = read(path)
        if not version_ok.search(text):
            problems.append(
                "E: %s never states the %s.x version scope (e.g. \"%s.x\") -- update the living doc"
                % (rel, major_minor, major_minor)
            )
        if RETIRED_NAME.search(text):
            problems.append("E: %s still names the retired project directory close-pure" % rel)
        for pat in STALE_DOC_MARKERS:
            m = pat.search(text)
            if m:
                problems.append(
                    "E: %s still carries a stale release marker %r -- dated history belongs in CHANGELOG-*.md"
                    % (rel, m.group(0))
                )
        if title_only is True and SEARCH_CLAIM.search(text):
            problems.append(
                "E: %s claims full-text history search is implemented, which the search entry no longer supports"
                % rel
            )
    if title_only is True:
        parity = root / "docs/CAPABILITY-MATRIX.md"
        if parity.exists():
            text = read(parity)
            row = next((l for l in text.splitlines() if "Full-text history search" in l), None)
            if row is None:
                problems.append(
                    "E: docs/CAPABILITY-MATRIX.md has no Full-text history search row -- the search limitation must be visible"
                )
            elif not re.search(r"\b(Partial|Missing)\b", row):
                problems.append(
                    "E: docs/CAPABILITY-MATRIX.md marks Full-text history search Implemented, but "
                    "close-gui/src/db.rs::search_sessions still matches titles with title LIKE and "
                    "does not query message_fts. Mark it Partial/Missing."
                )
    elif title_only is False:
        parity = root / "docs/CAPABILITY-MATRIX.md"
        if parity.exists():
            text = read(parity)
            row = next((l for l in text.splitlines() if "Full-text history search" in l), None)
            if row is not None and not re.search(r"\bImplemented\b", row):
                problems.append(
                    "E: close-gui/src/db.rs::search_sessions now queries message_fts, but "
                    "docs/CAPABILITY-MATRIX.md still marks Full-text history search Partial/Missing -- "
                    "update the parity row."
                )
    return checked, title_only


def read(path):
    return path.read_text(encoding="utf-8", errors="replace")


def git_listing_if_repo_root(root):
    """`git ls-files -z` for `root` ONLY when `root` is the top of a git tree.

    v3.1.1: `git -C <dir> ls-files` exits 0 with EMPTY output when <dir> is not
    tracked by an enclosing repository (an extracted package inside a CI
    workspace). Reading that as "no Markdown files" skipped every doc check and
    exited 0. Other directories fall back to the filesystem walk.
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
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return None


def md_files(root):
    """Every tracked Markdown file in the tree, minus output and internal logs."""
    out = git_listing_if_repo_root(root)
    if out is not None:
        names = [
            n
            for n in out.decode("utf-8", "replace").split("\0")
            if n and n.endswith(".md")
        ]
    else:
        names = [p.relative_to(root).as_posix() for p in sorted(root.rglob("*.md"))]
    skip = ("docs/evidence/", "archive/", "novel/", "target/", "node_modules/")
    out = []
    for n in names:
        if any(s in n for s in skip):
            continue
        # A released CHANGELOG is a dated record, not a living page: rewriting it
        # would be falsifying history. The gate polices the docs a reader acts on
        # today (README, INSTALL, docs/**, build & platform instructions).
        if pathlib.PurePosixPath(n).name.startswith("CHANGELOG"):
            continue
        out.append(root / n)
    return out


def default_features(root):
    """The feature names in [features] default = [...] of close-core."""
    text = read(root / "close-core/Cargo.toml")
    table = re.search(r"^\[features\]\s*$(.*?)(?=^\[|\Z)", text, re.M | re.S)
    if not table:
        return None
    block = table.group(1)
    m = re.search(r"^default\s*=\s*\[(.*?)\]", block, re.M | re.S)
    if not m:
        return []
    return [f.strip().strip('"') for f in m.group(1).replace("\n", " ").split(",") if f.strip()]


SANDBOX_PROVIDER = "close-core/src/sandbox_provider.rs"
SANDBOX_CORE = "close-core/src/sandbox.rs"
# v3.2: the kernel backends are compiled per target in the DEFAULT build (no
# default-off feature). The gate derives that truth from the source itself:
# sandbox_provider.rs must declare the platform-chain selector and confine
# entry point, sandbox.rs must resolve capability through the provider, and
# the sandbox must not be gated behind the legacy platform-native feature.
# Each platform branch must really exist, so deleting one while docs still
# claim three-platform kernel confinement turns the gate red.
BACKEND_BRANCHES = [
    ("macOS Seat" "belt", 'target_os = "macos"'),
    ("Linux bwrap/Landlock", 'target_os = "linux"'),
    ("Windows ACL", 'target_os = "windows"'),
]
BACKEND_RUNNERS = ["RunnerKind::Bwrap", "RunnerKind::Landlock", "RunnerKind::Seat" "belt", "RunnerKind::WindowsAcl"]
BACKEND_NAMES = [
    ("Seat" "belt", re.compile(r"seat" "belt", re.I)),
    ("bwrap", re.compile(r"bwrap", re.I)),
    ("Landlock", re.compile(r"landlock", re.I)),
    ("Windows ACL", re.compile(r"\bACL\b|restricted[ -]token", re.I)),
]
LIVING_SANDBOX_DOCS = [
    "README.md",
    "docs/v3/INSTALL.md",
    "docs/USER_MANUAL.md",
    "docs/CAPABILITY-MATRIX.md",
    "docs/v3/HARDENING.md",
    "docs/v3/SANDBOX-APPROVAL.md",
]


def read_source_or_module(root, rel):
    """Read a source file, or every file of a split module directory."""
    path = root / rel
    if path.is_file():
        return read(path)
    module_dir = root / rel[:-3]
    if module_dir.is_dir():
        return "\n".join(read(f) for f in sorted(module_dir.rglob("*.rs")))
    return ""


def sandbox_truth(root):
    """(kernel_default, provider_text, core_text) derived from the source tree."""
    provider = read_source_or_module(root, SANDBOX_PROVIDER)
    core = read_source_or_module(root, SANDBOX_CORE)
    kernel_default = (
        bool(provider)
        and "fn platform_chain" in provider
        and "pub fn confine_argv" in provider
        and "provider_host_available" in core
        and '#[cfg(feature = "platform-native")]' not in core
    )
    return kernel_default, provider, core


def check_sandbox(root, problems):
    kernel_default, provider, core = sandbox_truth(root)
    feats = default_features(root)
    if kernel_default:
        missing = [label for label, marker in BACKEND_BRANCHES if marker not in provider]
        if missing:
            problems.append(
                "A: the default build claims a kernel sandbox, but %s lacks the %s "
                "branch(es) -- the tree must compile a real backend for every platform it claims."
                % (SANDBOX_PROVIDER, ", ".join(missing))
            )
        for runner in BACKEND_RUNNERS:
            if runner not in provider:
                problems.append(
                    "A: the default build claims a kernel sandbox, but %s never names %s -- "
                    "the platform chain must be able to select that runner." % (SANDBOX_PROVIDER, runner)
                )
        if not core:
            problems.append("A: %s is missing -- the sandbox capability has no home" % SANDBOX_CORE)
    claims, tolerated = 0, 0

    for path in md_files(root):
        lines = read(path).splitlines()
        for i, line in enumerate(lines):
            if not any(p.search(line) for p in KERNEL_CLAIM):
                continue
            claims += 1
            window = lines[max(0, i - CORRECTION_WINDOW): i + CORRECTION_WINDOW + 1]
            if any(CORRECTION.search(w) for w in window):
                tolerated += 1
                continue
            rel = path.relative_to(root).as_posix()
            if kernel_default:
                problems.append(
                    "A: %s:%d: claims a macOS-only kernel sandbox, but the default build compiles "
                    "kernel backends for macOS Seat" "belt, Linux bwrap/Landlock and Windows ACL "
                    "(cfg branches + runtime probes, no default-off feature).\n     %s"
                    % (rel, i + 1, line.strip()[:120])
                )
            else:
                problems.append(
                    "A: %s:%d: claims a macOS-only kernel sandbox, but platform-native is not a "
                    "default feature (default = %s) -- the default build is policy-only on every "
                    "platform. Fix the sentence, or retire it with a dated correction note next to it.\n     %s"
                    % (rel, i + 1, feats or "[]", line.strip()[:120])
                )

    # The front door must say what the build actually does, in both directions.
    for rel in SANDBOX_MUST_STATE:
        path = root / rel
        if not path.exists():
            problems.append("A: %s is missing -- the sandbox claim has no home" % rel)
            continue
        text = read(path)
        paragraphs = [p for p in re.split(r"\n\s*\n", text) if p.strip()]
        if kernel_default:
            if any(POLICY_ONLY.search(p) for p in paragraphs):
                problems.append(
                    "A: %s still says a DEFAULT build is policy-only (the default build now compiles "
                    "the kernel backends: Seat" "belt / bwrap→Landlock / Windows ACL) -- the doc must "
                    "not understate the build." % rel
                )
            for label, pattern in BACKEND_NAMES:
                if not pattern.search(text):
                    problems.append(
                        "A: %s never names the %s backend, so it cannot describe the kernel "
                        "sandbox a default build now has." % (rel, label)
                    )
        elif not any(POLICY_ONLY.search(p) for p in paragraphs):
            problems.append(
                "A: %s must contain a paragraph stating that a DEFAULT build is in-process "
                "policy only (policy-only / path allowlist) -- the doc and close-core/Cargo.toml "
                "must agree in both directions." % rel
            )

    # Living sandbox docs must not keep the stale policy-only story either.
    if kernel_default:
        for rel in LIVING_SANDBOX_DOCS:
            path = root / rel
            if not path.exists():
                continue
            paragraphs = [p for p in re.split(r"\n\s*\n", read(path)) if p.strip()]
            if any(POLICY_ONLY.search(p) for p in paragraphs):
                problems.append(
                    "A: %s still says a DEFAULT build is policy-only -- update the living doc "
                    "(or retire the sentence with a dated correction note)." % rel
                )
    return claims, "kernel" if kernel_default else "policy-only"


def bundle_scan_docs(root):
    """BUNDLE_DOCS plus every tracked HANDOFF.md in the tree.

    v3.0.6 (P1-89 follow-up): the generated HANDOFF tree once carried a shared
    tail saying "third-party binaries (Python / Ollama / model weights)" in 64
    files, and none were scanned. The same contradiction DOC-001 fixed elsewhere
    then stayed live in the documents readers were pointed at first.

    A per-file list would rot the moment somebody adds a directory, so this is a
    rule: every tracked HANDOFF.md is a living document.
    """
    docs = list(BUNDLE_DOCS)
    for path in md_files(root):
        if path.name != "HANDOFF.md":
            continue
        rel = path.relative_to(root).as_posix()
        if rel not in docs:
            docs.append(rel)
    return docs


def manifest_dests(root):
    text = read(root / "build/runtime-manifest.toml")
    return {m.group(1) for m in re.finditer(r'^\s*dest\s*=\s*"([^"]+)"', text, re.M)}


def real_resource_dirs(root):
    """Top-level entries that really exist under close-app/resources/.

    Zero-byte files are ignored on purpose: CI and the source packager create
    empty placeholders so cargo check works in a fresh checkout, and a
    placeholder is not a shipped payload.
    """
    base = root / "close-app/resources"
    names = set()
    if not base.is_dir():
        return names
    for entry in base.iterdir():
        if entry.is_dir():
            names.add(entry.name)
        elif entry.suffix != ".md" and entry.stat().st_size:
            names.add(entry.name)
    return names


def bundle_dirs(root):
    """resources/<dir>/ keys of close-app/tauri.conf.json.

    Only directory entries carry a payload; single-file resources (a generated
    build-info.json) are not something a doc claims to ship.
    """
    text = read(root / "close-app/tauri.conf.json")
    return {m.group(1) for m in re.finditer(r'"resources/([A-Za-z0-9_.\-]+)/"', text)}


def check_bundle(root, problems):
    packed = manifest_dests(root) | real_resource_dirs(root)
    declared = bundle_dirs(root)
    for name in sorted(declared):
        if name not in packed:
            problems.append(
                "B: close-app/tauri.conf.json bundles resources/%s/, but %s is neither a dest "
                "in build/runtime-manifest.toml nor a directory under close-app/resources/ -- "
                "the bundle would reference a payload nothing stages." % (name, name)
            )

    scanned, hits = 0, 0
    for rel in bundle_scan_docs(root):
        path = root / rel
        if not path.exists():
            continue
        scanned += 1
        lines = read(path).splitlines()
        for i, line in enumerate(lines):
            if not BUNDLE_VERB.search(line):
                continue
            # A retired claim reads as "nothing named ollama is a manifest entry"
            # on the line before the word itself, so look at the paragraph's lines.
            window = "\n".join(lines[max(0, i - 2): i + 3])
            if BUNDLE_ESCAPE.search(window):
                continue
            for name, (pattern, key) in PAYLOAD.items():
                if not re.search(pattern, line, re.I) or key in packed:
                    continue
                hits += 1
                problems.append(
                    "B: %s:%d: says the app/installer carries %s, but nothing stages it: no "
                    "dest = \"%s\" in build/runtime-manifest.toml, no "
                    "close-app/resources/%s/, no resources/%s/ in tauri.conf.json.\n     %s"
                    % (rel, i + 1, name, name, name, name, line.strip()[:120])
                )
    return scanned, sorted(packed)


def payload_dir_names(root):
    """Every directory name a doc may legitimately write as resources/<name>/.

    Manifest dests + real directories + both sides of the tauri.conf.json
    resources mapping (the KEY is the staging path, the VALUE is the name inside
    the installed bundle, and prose uses both).
    """
    names = set(manifest_dests(root)) | set(real_resource_dirs(root))
    names |= set(bundle_dirs(root))
    try:
        text = read(root / "close-app/tauri.conf.json")
    except OSError:
        text = ""
    for m in re.finditer(r'"resources/([A-Za-z0-9_.\-]+)/"\s*:\s*"([^"]+)"', text):
        names.add(m.group(1))
        value = m.group(2).rstrip("/")
        if value:
            names.add(pathlib.PurePosixPath(value).name)
    return names


def check_payload_dirs(root, problems):
    """D: a doc may not name a resources/<dir>/ that nothing stages."""
    allowed = payload_dir_names(root)
    scanned, hits = 0, 0
    for rel in bundle_scan_docs(root):
        path = root / rel
        if not path.exists():
            continue
        scanned += 1
        lines = read(path).splitlines()
        for i, line in enumerate(lines):
            for m in PAYLOAD_PATH.finditer(line):
                name = m.group(1)
                if name in allowed or name.endswith(".md"):
                    continue
                window = "\n".join(lines[max(0, i - 2): i + 3])
                if BUNDLE_ESCAPE.search(window):
                    continue
                hits += 1
                problems.append(
                    "D: %s:%d: names resources/%s/, but nothing stages that directory: no "
                    "dest = %s in build/runtime-manifest.toml, no close-app/resources/%s/"
                    ", no resources/%s/ in close-app/tauri.conf.json.\n     %s"
                    % (rel, i + 1, name, chr(34) + name + chr(34), name, name, line.strip()[:120])
                )
    return scanned, hits


def check_install_version(root, problems):
    text = read(root / "Cargo.toml")
    table = re.search(r"^\[workspace\.package\]\s*$(.*?)(?=^\[|\Z)", text, re.M | re.S)
    m = re.search(r'^\s*version\s*=\s*"([^"]+)"', table.group(1), re.M) if table else None
    version = m.group(1) if m else "?"
    path = root / INSTALL_DOC
    if not path.exists():
        return version, []
    found = CONCRETE_DMG.findall(read(path))
    for got in found:
        if got != version:
            problems.append(
                "C: %s names Close-Agent-%s-... while the workspace is %s -- write "
                "Close-Agent-<ver>-... or match the version." % (INSTALL_DOC, got, version)
            )
    return version, found


def main(root):
    problems = []
    claims, mode = check_sandbox(root, problems)
    scanned, packed = check_bundle(root, problems)
    d_scanned, d_hits = check_payload_dirs(root, problems)
    version, found = check_install_version(root, problems)
    e_scanned, title_only = check_user_docs(root, problems)

    print("sandbox: default build -> %s (derived from sandbox_provider.rs); %d kernel-sandbox sentence(s) scanned"
          % (mode, claims))
    print("bundle : staged/explainable payloads = %s; %d doc(s) scanned"
          % (", ".join(packed) or "(none)", scanned))
    print("payload: %d doc(s) scanned, %d unstaged resources/<dir>/ claim(s)"
          % (d_scanned, d_hits))
    print("version: workspace %s; INSTALL names %s"
          % (version, ", ".join(found) if found else "no concrete version (uses <ver>)"))
    search_mode = "unknown" if title_only is None else ("title-only" if title_only else "message-fts")
    print("userdocs: %d living doc(s) scanned; search_sessions = %s" % (e_scanned, search_mode))
    for problem in problems:
        print(problem)
    print("documentation claims: %d do not match the code" % len(problems))
    return 1 if problems else 0


if __name__ == "__main__":
    here = pathlib.Path(__file__).resolve().parent.parent
    sys.exit(main(pathlib.Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else here))
