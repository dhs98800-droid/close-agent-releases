#!/usr/bin/env python3
"""Check that the release repository, update source and workflows agree.

Source of truth: docs/release-format.toml [repo] (owner/name/manifest_url).
Every pointer that ships to users or runs in CI must name that same repository:

  * .github/workflows/release.yml --repo argument;
  * close-core/src/update/mod.rs DEFAULT_UPDATE_REPO / DEFAULT_MANIFEST_URL;
  * [update_assets] produced_by: a real producer script that exists (and the
    macOS DMG flow actually calls it), or an explicit "none..." marker saying
    the platform has no update asset;
  * the changelog gate points at docs/CHANGELOG-<version>.md (4.x location) or
    the legacy root CHANGELOG-<version>.md.

Exit 0 = consistent; 1 = drift with file:line details.
"""
import pathlib
import re
import sys


def fail(problems, msg):
    problems.append(msg)


def read(root, rel, problems):
    p = root / rel
    if not p.is_file():
        fail(problems, f"missing {rel}")
        return ""
    return p.read_text(encoding="utf-8")


def parse_repo(toml_text, problems):
    owner = re.search(r'^owner\s*=\s*"([^"]+)"', toml_text, re.M)
    name = re.search(r'^name\s*=\s*"([^"]+)"', toml_text, re.M)
    url = re.search(r'^manifest_url\s*=\s*"([^"]+)"', toml_text, re.M)
    if not (owner and name and url):
        fail(problems, "docs/release-format.toml: [repo] needs owner, name and manifest_url")
        return None
    owner, name, url = owner.group(1), name.group(1), url.group(1)
    want = f"https://github.com/{owner}/{name}/releases/latest/download/latest.json"
    if url != want:
        fail(problems, f"docs/release-format.toml: manifest_url {url!r} != {want!r}")
    return owner, name, url


def parse_update_assets(toml_text):
    out = []
    in_section = False
    for line in toml_text.splitlines():
        s = line.strip()
        if s.startswith("["):
            in_section = s == "[update_assets]"
            continue
        if not in_section or not s or s.startswith("#") or "=" not in s:
            continue
        key, rhs = s.split("=", 1)
        asset = re.search(r'asset\s*=\s*"([^"]*)"', rhs)
        kind = re.search(r'kind\s*=\s*"([^"]*)"', rhs)
        produced = re.search(r'produced_by\s*=\s*"([^"]*)"', rhs)
        out.append((key.strip(), asset.group(1) if asset else "",
                    kind.group(1) if kind else "",
                    produced.group(1) if produced else ""))
    return out


def main() -> int:
    root = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()
    problems = []
    toml = read(root, "docs/release-format.toml", problems)
    parsed = parse_repo(toml, problems) if toml else None
    if not parsed:
        for p in problems:
            print("FAIL:", p, file=sys.stderr)
        return 1
    owner, name, url = parsed
    slug = f"{owner}/{name}"

    # Workflow: --repo and the changelog gate.
    wf = read(root, ".github/workflows/release.yml", problems)
    repos = re.findall(r'--repo\s+([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)', wf)
    if not repos:
        fail(problems, ".github/workflows/release.yml: no --repo <owner/name> in the manifest dry run")
    for r in repos:
        if r != slug:
            fail(problems, f".github/workflows/release.yml: --repo {r} != {slug}")
    if "docs/CHANGELOG-$V.md" not in wf:
        fail(problems, ".github/workflows/release.yml: changelog gate must check docs/CHANGELOG-$V.md")

    # Rust constants used by the CLI / settings surface.
    upd = read(root, "close-core/src/update/mod.rs", problems)
    m_repo = re.search(r'DEFAULT_UPDATE_REPO:\s*&str\s*=\s*"([^"]+)"', upd)
    m_url = re.search(r'DEFAULT_MANIFEST_URL:\s*&str\s*=\s*(?:\n\s*)?"([^"]+)"', upd)
    if not m_repo or m_repo.group(1) != slug:
        fail(problems, "close-core/src/update/mod.rs: DEFAULT_UPDATE_REPO must equal " + slug)
    if not m_url or m_url.group(1) != url:
        fail(problems, "close-core/src/update/mod.rs: DEFAULT_MANIFEST_URL must equal " + url)

    # update_assets producers: a real script path, or an explicit none marker.
    for key, asset, kind, produced in parse_update_assets(toml):
        if not asset or not kind or not produced:
            fail(problems, f"[update_assets].{key}: needs asset, kind and produced_by")
            continue
        if kind not in ("app-bundle-zip", "portable-zip", "appimage", "executable"):
            fail(problems, f"[update_assets].{key}: kind {kind!r} is not an updater kind")
        if produced.startswith("none"):
            if key == "windows-x86_64" and "portable-zip" not in kind:
                fail(problems, f"[update_assets].{key}: unexpected kind")
            continue
        first = produced.split()[0]
        if first.startswith("scripts/"):
            if not (root / first).is_file():
                fail(problems, f"[update_assets].{key}: producer script {first} does not exist")
        for part in [p.strip() for p in produced.split("->")]:
            tok = part.split()[0]
            if tok.startswith("scripts/") and not (root / tok).is_file():
                fail(problems, f"[update_assets].{key}: producer step {tok} does not exist")
    # macOS DMG flow must actually call the update-zip producer it names.
    dmg = read(root, "scripts/build-macos-dmg.sh", problems)
    if "package-macos-app-zip.sh" not in dmg:
        fail(problems, "scripts/build-macos-dmg.sh does not call scripts/package-macos-app-zip.sh")
    for key, asset, kind, produced in parse_update_assets(toml):
        if key.startswith("macos-") and "package-macos-app-zip.sh" in produced:
            if not (root / "scripts/package-macos-app-zip.sh").is_file():
                fail(problems, "scripts/package-macos-app-zip.sh is missing")

    if problems:
        for p in problems:
            print("FAIL:", p, file=sys.stderr)
        return 1
    print(f"release config: OK ({slug}; {len(parse_update_assets(toml))} update asset rows)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
