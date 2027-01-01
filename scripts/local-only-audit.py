#!/usr/bin/env python3
"""Local-only audit: Close Agent stays local-first, with no cloud-only features.

The product decision is explicit: no cloud account/login/OAuth, no cloud
sync/storage/hosting, no cloud-vendor-exclusive provider or channel (Azure
OpenAI, Vertex AI, AWS Bedrock, Cloudflare Workers AI, GitHub Models), and no
cloud-dependent extension marketplace or probing. Generic model interfaces
(OpenAI-compatible, Anthropic, Gemini) stay, adapted equally for every endpoint.

This gate scans the user-facing surfaces:
  1. living docs + bilingual docs in scope for cloud/account/login/OAuth/
     marketplace/cloud-exclusive vendor wording;
  2. GUI dictionaries (en/zh + the seven locale overlays) and index.html for
     cloud wording, cloud-exclusive keys and vendor URLs;
  3. terminal catalogue close-cli/src/i18n.rs;
  4. close-core vendor table + protocol helpers for cloud-exclusive providers;
  5. Cargo manifests for cloud SDK dependencies.

Usage: python3 scripts/no-cloud-audit.py [repo-root] [--json]
Exit: 0 clean, 1 violation, 2 unreadable.
"""
import json
import pathlib
import re
import sys

DOC_FILES = [
    "README.md", "docs/USER_MANUAL.md", "docs/ARCHITECTURE.md",
    "CONTRIBUTING.md", "CONTRIBUTING.zh.md",
    "docs/architecture-overview.md", "docs/architecture-overview.zh.md",
    "docs/security.md", "docs/security.zh.md", "docs/testing.md", "docs/testing.zh.md",
    "docs/development.md", "docs/development.zh.md", "docs/glossary.md", "docs/glossary.zh.md",
]
DOC_GLOBS = [
    "docs/i18n/*.md", "docs/subsystems/*.md", "docs/cli/*.md",
    "benchmarks/README*.md", "benchmarks/*/README*.md",
]
GUI_TEXT_FILES = [
    "close-gui/web/index.html", "close-gui/web/i18n-core.js",
    "close-gui/web/i18n-de.js", "close-gui/web/i18n-fr.js", "close-gui/web/i18n-es.js",
    "close-gui/web/i18n-pt.js", "close-gui/web/i18n-ja.js", "close-gui/web/i18n-ko.js",
    "close-gui/web/i18n-ru.js", "close-gui/web/i18n-switch.js",
]
GUI_JS_FILES = [
    "close-gui/web/app-core.js", "close-gui/web/app-chat.js", "close-gui/web/app-tools.js",
    "close-gui/web/app-sessions.js", "close-gui/web/app-shell.js", "close-gui/web/wizard.js",
    "close-gui/web/sidebar-ia.js",
]
TERMINAL_FILES = ["close-cli/src/i18n.rs"]
BACKEND_FILES = [
    "close-core/src/vendors.rs", "close-core/src/prompt_pack.rs",
    "close-core/src/thinking/", "close-core/src/vendor_presets.rs",
]
MANIFESTS = ["Cargo.toml"]

# Cloud-only concepts. Kept narrow enough that "signing a plugin" or a provider
# error talking about an API billing quota is not a false positive.
DOC_FORBIDDEN = [
    re.compile(r"\bcloud\b", re.I),
    re.compile(r"\b(azure|vertex|bedrock|cloudflare|aiplatform|cognitiveservices|openai\.azure)\b", re.I),
    re.compile(r"\boauth\b", re.I),
    re.compile(r"\b(log[ -]?in|sign[ -]?in)\b", re.I),
    re.compile(r"\bmarketplace\b", re.I),
    re.compile(r"\bcloud\s+(sync|storage|hosting|accounts?|vendors?|metadata|models?|services?|platform|endpoint)\b", re.I),
    re.compile(r"(account\s+sign[- ]?in|app\s+marketplace|plugin\s+marketplace)", re.I),
]
GUI_FORBIDDEN_TEXT = [
    re.compile(r"\bcloud\b", re.I),
    re.compile(r"\b(azure|vertex|bedrock|cloudflare|aiplatform|oauth|marketplace|login)\b", re.I),
    re.compile(r"\bcloud\b|\bnuage\b|\bnube\b|\bnuvem\b|\u043e\u0431\u043b\u0430\u043a", re.I),
]
GUI_FORBIDDEN_JS = [
    re.compile(r"\b(azure|vertex|bedrock|cloudflare|aiplatform|oauth|marketplace)\b", re.I),
]
BACKEND_FORBIDDEN = [
    re.compile(r'"\s*(azure|vertex|bedrock|cloudflare|github)\s*"'),
    re.compile(r"(openai\.azure|aiplatform\.googleapis|bedrock-runtime|api\.cloudflare\.com|cognitiveservices\.azure\.com|models\.inference\.ai\.azure\.com)"),
    re.compile(r'"azure"\s*=>'),
]
MANIFEST_FORBIDDEN = re.compile(r"(aws-sdk|azure_|google-cloud|firebase|octocrab|reqwest-oauth)", re.I)
URL_RE = re.compile(r"https?://[^\s\"'<>]+")


def strip_urls(text):
    return URL_RE.sub(" ", text)


def scan_lines(text, patterns, rel, problems, strip_url=False):
    for idx, line in enumerate(text.splitlines(), 1):
        candidate = strip_urls(line) if strip_url else line
        for pat in patterns:
            m = pat.search(candidate)
            if m:
                problems.append(f"{rel}:{idx}: forbidden cloud term {m.group(0)!r}: {line.strip()[:110]}")
                break


def audit(root):
    root = pathlib.Path(root).resolve()
    problems = []
    scanned = 0
    docs = []
    for rel in DOC_FILES:
        p = root / rel
        if p.is_file():
            docs.append(p)
    for pat in DOC_GLOBS:
        docs.extend(sorted(root.glob(pat)))
    seen = set()
    for p in docs:
        if p in seen:
            continue
        seen.add(p)
        rel = p.relative_to(root).as_posix()
        scan_lines(p.read_text(encoding="utf-8", errors="replace"), DOC_FORBIDDEN, rel, problems)
        scanned += 1

    for rel in GUI_TEXT_FILES:
        p = root / rel
        if not p.is_file():
            continue
        text = p.read_text(encoding="utf-8", errors="replace")
        scan_lines(text, GUI_FORBIDDEN_TEXT, rel, problems)
        # Raw scan for cloud-exclusive vendor URLs/keys before URL stripping.
        for pat in (r"azure|vertex|bedrock|cloudflare|aiplatform", r"wizard\.cloud\.|wizard\.step1\.cloudTitle|wizard\.step2\.cloudHint|set\.cap\.cloud|vendor\.kind\.cloud|vendor\.(azure|bedrock|cloudflare|github|amazon)"):
            m = re.search(pat, text, re.I)
            if m:
                problems.append(f"{rel}: raw cloud-exclusive identifier/term {m.group(0)!r}")
        scanned += 1

    for rel in GUI_JS_FILES:
        p = root / rel
        if not p.is_file():
            continue
        text = strip_urls(p.read_text(encoding="utf-8", errors="replace"))
        scan_lines(text, GUI_FORBIDDEN_JS, rel + " (urls stripped)", problems)
        scanned += 1

    for rel in TERMINAL_FILES:
        p = root / rel
        if p.is_file():
            scan_lines(p.read_text(encoding="utf-8", errors="replace"), GUI_FORBIDDEN_TEXT, rel, problems)
            scanned += 1

    for rel in BACKEND_FILES:
        p = root / rel
        files = [p] if p.is_file() else (sorted(p.rglob("*.rs")) if p.is_dir() else [])
        for f in files:
            frel = f.relative_to(root).as_posix()
            scan_lines(f.read_text(encoding="utf-8", errors="replace"), BACKEND_FORBIDDEN, frel, problems)
            scanned += 1

    for rel in MANIFESTS:
        p = root / rel
        if not p.is_file():
            continue
        scan_lines(p.read_text(encoding="utf-8", errors="replace"), [MANIFEST_FORBIDDEN], rel, problems)
        scanned += 1

    if scanned == 0:
        raise FileNotFoundError("no audited surfaces found under %s" % root)
    return problems, {"scanned": scanned, "problems": len(problems)}


def main(argv):
    as_json = "--json" in argv
    args = [a for a in argv[1:] if a != "--json"]
    root = args[0] if args else str(pathlib.Path(__file__).resolve().parent.parent)
    try:
        problems, summary = audit(root)
    except Exception as exc:
        sys.stderr.write(f"local-only-audit: {exc}\n")
        return 2
    if as_json:
        print(json.dumps({"summary": summary, "problems": problems}, ensure_ascii=False, indent=2))
    else:
        print(f"local-only audit: {summary['scanned']} surface(s) scanned, {summary['problems']} violation(s)")
        for p in problems[:60]:
            print("  - " + p)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
