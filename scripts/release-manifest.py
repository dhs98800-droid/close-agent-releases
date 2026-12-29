#!/usr/bin/env python3
"""Generate latest.json for a Close Agent release.

Usage:
  python3 scripts/release-manifest.py --dist dist --version 1.3.5 \
      --repo owner/name [--base-url https://...] [--repo-dir dist]

The manifest is the ONLY thing the updater trusts for "is there a newer
version"; GitHub asset dates are never used (they change on re-upload and have
no ordering guarantee).

What the updater accepts (see close-core/src/update/ `KINDS`):
  macos-*   kind "app-bundle-zip"  a ZIP whose root holds `Close Agent.app`
  windows-* kind "portable-zip"    a ZIP of the portable directory
  linux-*   kind "appimage"        the AppImage file itself

A `.dmg` is the MANUAL installer, not an update unit: it is skipped on purpose.
A `.deb` needs root and is not an update unit either. Both are still published
as release assets; they just do not appear in the manifest.

Rules enforced here:
  * every asset name must match a known platform pattern (see PLATFORMS);
  * an auto-update asset must carry the requested --version in its filename,
    so a stale file left in --dist is never published under the new version;
  * at least one platform asset is required;
  * sha256 and size are computed from the file, never typed by hand;
  * duplicate platform is an error (one asset per platform);
  * the output is deterministic: sorted keys, and published_at comes from
    --published-at, or SOURCE_DATE_EPOCH when set, or stays empty ("") when
    neither is given. It is never read from the wall clock.
"""
import argparse
import datetime
import hashlib
import json
import os
import re
import sys

# (regex on the filename, platform id, manifest kind or None to skip)
PLATFORMS = [
    # v5.0.0: standalone CLI executables (self-contained, one file per platform).
    (r"linux-x86_64-cli(?:\.exe)?$", "linux-x86_64", "executable"),
    (r"windows-x64-cli\.exe$", "windows-x86_64", "executable"),
    (r"macos-aarch64.*\.zip$", "macos-aarch64", "app-bundle-zip"),
    (r"macos-x86_64.*\.zip$", "macos-x86_64", "app-bundle-zip"),
    (r"windows-x64.*\.zip$", "windows-x86_64", "portable-zip"),
    (r"windows-arm64.*\.zip$", "windows-aarch64", "portable-zip"),
    (r"linux-x86_64.*\.(?:AppImage|appimage)$", "linux-x86_64", "appimage"),
    (r"linux-aarch64.*\.(?:AppImage|appimage)$", "linux-aarch64", "appimage"),
    # OS-family archives: serve any architecture of that OS that has no exact
    # entry (for example linux-riscv64 or an unknown Linux ABI).
    (r"-(macos|windows|linux)\.zip$", None, "portable-zip"),
    # Generic archive: the updater resolves any platform without an exact or
    # family entry to `generic` / `portable` / `any` / `all` (never hard-coded).
    (r"-generic\.zip$", "generic", "portable-zip"),
    # Published, but not auto-updatable: the updater refuses these kinds.
    (r"macos-.*\.dmg$", None, None),
    (r"linux-.*\.deb$", None, None),
    (r"windows-.*\.exe$", None, None),
]


def sha256(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def match_platform(name: str):
    """(platform, kind) or None when the file is not an auto-update asset.

    The OS-family patterns (e.g. ``Close-Agent-1.0.0-linux.zip``) derive their
    platform key from capture group 1 (`linux`, `windows`, `macos`).
    """
    low = name.lower()
    for pattern, platform, kind in PLATFORMS:
        m = re.search(pattern, low)
        if m:
            if platform is None and kind is not None and m.groups():
                return m.group(1), kind
            return platform, kind
    return None


def name_matches_version(name: str, version: str) -> bool:
    """True when the asset filename carries this exact version as a token.

    Boundary-checked so 3.0.1 does not match inside 3.0.10, and the optional
    leading "v" covers Close-Agent-v3.0.10-... spellings.
    """
    pattern = r"(?<![0-9A-Za-z.])v?" + re.escape(version) + r"(?![0-9A-Za-z.])"
    return re.search(pattern, name, re.IGNORECASE) is not None


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--dist", required=True, help="directory holding the built artifacts")
    ap.add_argument("--version", required=True, help="release version, e.g. 1.3.5")
    ap.add_argument("--repo", required=True, help="GitHub owner/name, e.g. acme/close-agent")
    ap.add_argument("--base-url", default="", help="override the asset base URL (mirror)")
    ap.add_argument("--out", default="", help="output path (default <dist>/latest.json)")
    ap.add_argument("--notes-url", default="")
    ap.add_argument("--published-at", default="",
                    help="explicit RFC3339 UTC timestamp (default: SOURCE_DATE_EPOCH, else empty)")
    args = ap.parse_args()

    version = args.version.strip().lstrip("v")
    if not re.fullmatch(r"\d+\.\d+\.\d+([-.][0-9A-Za-z.]+)?", version):
        print(f"invalid version: {version!r}", file=sys.stderr)
        return 2
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", args.repo):
        print(f"invalid repo: {args.repo!r} (expected owner/name)", file=sys.stderr)
        return 2

    dist = args.dist
    if not os.path.isdir(dist):
        print(f"not a directory: {dist}", file=sys.stderr)
        return 2

    if args.published_at:
        published_at = args.published_at.strip()
        if not re.fullmatch(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z", published_at):
            print(f"invalid --published-at: {published_at!r} (expected YYYY-MM-DDTHH:MM:SSZ)",
                  file=sys.stderr)
            return 2
    elif os.environ.get("SOURCE_DATE_EPOCH"):
        try:
            epoch = int(os.environ["SOURCE_DATE_EPOCH"])
            published_at = datetime.datetime.fromtimestamp(
                epoch, datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        except (ValueError, OverflowError) as exc:
            print(f"invalid SOURCE_DATE_EPOCH: {exc}", file=sys.stderr)
            return 2
    else:
        published_at = ""

    base = args.base_url.rstrip("/")
    platforms = {}
    skipped = []
    for name in sorted(os.listdir(dist)):
        path = os.path.join(dist, name)
        if not os.path.isfile(path) or name == "latest.json":
            continue
        matched = match_platform(name)
        if matched is None:
            continue
        platform, kind = matched
        if kind is None:
            skipped.append(name)
            continue
        if not name_matches_version(name, version):
            print(f"  skipped (filename does not carry version {version}): {name}")
            continue
        if platform in platforms:
            print(f"duplicate asset for {platform}: {platforms[platform]['name']} and {name}", file=sys.stderr)
            return 2
        url = (
            f"{base}/{name}"
            if base
            else f"https://github.com/{args.repo}/releases/download/v{version}/{name}"
        )
        platforms[platform] = {
            "url": url,
            "sha256": sha256(path),
            "size": os.path.getsize(path),
            "kind": kind,
            "name": name,
        }

    if not platforms:
        print("no auto-update asset matched; nothing to publish", file=sys.stderr)
        return 2

    manifest = {
        "version": version,
        "published_at": published_at,
        "notes_url": args.notes_url,
        "platforms": {
            platform: {k: v for k, v in entry.items() if k != "name"}
            for platform, entry in platforms.items()
        },
    }
    out = args.out or os.path.join(dist, "latest.json")
    with open(out, "w", encoding="utf-8") as f:
        json.dump(manifest, f, ensure_ascii=False, indent=2, sort_keys=True)
        f.write("\n")
    for name in skipped:
        print(f"  skipped (manual download only, not an update unit): {name}")
    print(f"wrote {out} ({len(platforms)} platform(s))")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
