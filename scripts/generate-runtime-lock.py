#!/usr/bin/env python3
"""Generate build/runtime-lock/<target>.json from build/runtime-manifest.toml.

The lock is the *resolved* answer for one target: exact version, exact URL, exact
SHA-256, exact size. In the source ZIP it is deliberately empty (url/sha256 are
""), because the ZIP never carries third-party binaries or the account that hosts
them. `scripts/generate-runtime-lock.py` fills it in from a file you already have.

Shape is intentionally the same four keys the manifest uses, so a reader can diff
manifest vs lock and see only what got pinned.
"""
import json
import re
import sys
from pathlib import Path

MANIFEST = Path("build/runtime-manifest.toml")
TARGETS = Path("build/targets.toml")
OUT = Path("build/runtime-lock")


def release_version() -> str:
    """Read the version from the workspace manifest.

    A hard-coded string here silently drifted (it still said 1.0.95 while the
    tree was at 1.0.96), so every lock file claimed the wrong release.
    """
    text = Path("Cargo.toml").read_text()
    m = re.search(r'^version\s*=\s*"([^"]+)"', text, re.M)
    return m.group(1) if m else "0.0.0"


VERSION = release_version()

SCHEMA = 1


def parse_manifest(text: str):
    """Minimal TOML reader for [[runtime]] blocks (same fields the scripts read)."""
    entries = []
    cur = None
    for line in text.split("\n"):
        s = line.strip()
        if s.startswith("[[runtime]]"):
            if cur:
                entries.append(cur)
            cur = {}
            continue
        if cur is None:
            continue
        m = re.match(r'^([a-z_0-9]+)\s*=\s*"([^"]*)"', s)
        if m:
            cur[m.group(1)] = m.group(2)
            continue
        m = re.match(r"^([a-z_0-9]+)\s*=\s*(true|false)", s)
        if m:
            cur[m.group(1)] = m.group(2) == "true"
            continue
        m = re.match(r"^([a-z_0-9]+)\s*=\s*(\d+)\s*$", s)
        if m:
            cur[m.group(1)] = int(m.group(2))
    if cur:
        entries.append(cur)
    return entries


def runtime_dirs(text: str):
    """target id -> runtime_dir (falls back to the id)."""
    out = {}
    cur_id = None
    for line in text.split("\n"):
        s = line.strip()
        m = re.match(r'^id\s*=\s*"([^"]*)"', s)
        if m:
            cur_id = m.group(1)
            out[cur_id] = cur_id
            continue
        m = re.match(r'^runtime_dir\s*=\s*"([^"]*)"', s)
        if m and cur_id:
            out[cur_id] = m.group(1)
    return out


def kind_of(path: Path) -> str:
    name = path.name.lower()
    for suffix, kind in ((".tar.gz", "tar.gz"), (".tgz", "tar.gz"), (".tar.xz", "tar.xz"),
                         (".zip", "zip"), (".exe", "exe")):
        if name.endswith(suffix):
            return kind
    return "auto"


def sha256_of(path: Path) -> str:
    import hashlib
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def apply_pin(doc: dict, spec: str, url_prefix: str) -> bool:
    """Pin one resource from a local artifact: sha256 + size + kind (+ url)."""
    if "=" not in spec:
        print(f"--pin expects name=path, got {spec!r}", file=sys.stderr)
        return False
    name, raw = spec.split("=", 1)
    artifact = Path(raw)
    if not artifact.is_file():
        print(f"--pin {name}: {artifact} is not a file", file=sys.stderr)
        return False
    sha = sha256_of(artifact)
    size = artifact.stat().st_size
    kind = kind_of(artifact)
    for r in doc.get("resources", []):
        if r.get("name") != name:
            continue
        r["sha256"] = sha
        r["size"] = size
        r["kind"] = kind
        if url_prefix:
            r["url"] = url_prefix.rstrip("/") + "/" + artifact.name
        print(f"pinned {name}: sha256={sha[:12]}… size={size} kind={kind}"
              + (f" url={r['url']}" if url_prefix else ""))
        return True
    print(f"--pin {name}: not a resource of {doc.get('target')}", file=sys.stderr)
    return False


def diff_doc(existing: dict, expected: dict) -> list[str]:
    """Field-level differences between a lock on disk and the manifest.

    v1.1.3 (task D): the locks had drifted from the manifest in two ways nobody
    noticed — a missing `close-mcp` entry for linux-x86_64 and every `close-cli`
    version still reading 1.0.107 while the manifest said 1.1.3. A whole-file
    diff would have buried that in reformatting noise, so compare the fields
    that carry meaning and say which one is wrong.
    """
    out = []
    for key in ("schema", "release", "target", "runtime_dir"):
        if existing.get(key) != expected.get(key):
            out.append(f"{key}: lock={existing.get(key)!r} manifest={expected.get(key)!r}")
    have = {r.get("name"): r for r in existing.get("resources", [])}
    want = {r.get("name"): r for r in expected.get("resources", [])}
    for name in sorted(set(have) - set(want)):
        out.append(f"resource {name}: in the lock but not in the manifest")
    for name in sorted(set(want) - set(have)):
        out.append(f"resource {name}: in the manifest but missing from the lock")
    for name in sorted(set(have) & set(want)):
        for key in ("version", "dest", "required", "bundled"):
            if have[name].get(key) != want[name].get(key):
                out.append(
                    f"resource {name}.{key}: lock={have[name].get(key)!r} "
                    f"manifest={want[name].get(key)!r}"
                )
        # url/sha256/size/arch are allowed to be empty in the source ZIP (that is
        # what CLOSE_REQUIRE_PINNED is for) but they must never CONTRADICT: a
        # lock that pins a digest for a different version is worse than no pin.
        if have[name].get("sha256") and have[name].get("sha256") != want[name].get("sha256"):
            out.append(f"resource {name}.sha256: lock is pinned to a different archive than the manifest")
    return out


def main() -> int:
    pins: list[str] = []
    url_prefix = ""
    only_target = ""
    verify_only = False
    argv = sys.argv[1:]
    i = 0
    while i < len(argv):
        if argv[i] == "--verify":
            verify_only = True; i += 1; continue
        if argv[i] == "--pin" and i + 1 < len(argv):
            pins.append(argv[i + 1]); i += 2; continue
        if argv[i] == "--target" and i + 1 < len(argv):
            only_target = argv[i + 1]; i += 2; continue
        if argv[i] == "--url-prefix" and i + 1 < len(argv):
            url_prefix = argv[i + 1]; i += 2; continue
        if argv[i] in ("-h", "--help"):
            print(
                "usage: generate-runtime-lock.py [--target ID] [--pin name=path]... "
                "[--url-prefix BASE] [--verify]\n\n"
                "  --verify  read-only: compare build/runtime-lock/*.json with\n"
                "            build/runtime-manifest.toml and exit 1 on drift"
            )
            return 0
        print(f"unknown argument: {argv[i]}", file=sys.stderr)
        return 2

    if pins and not only_target:
        print("--pin needs --target: an artifact belongs to ONE platform, and pinning it "
              "into every lock would put a macOS archive in the Windows lock",
              file=sys.stderr)
        return 2

    if not MANIFEST.is_file():
        print(f"missing {MANIFEST}", file=sys.stderr)
        return 2
    entries = parse_manifest(MANIFEST.read_text())
    dirs = runtime_dirs(TARGETS.read_text()) if TARGETS.is_file() else {}

    known = sorted(dirs) or sorted({e.get("target", "") for e in entries} - {"", "*"})
    by_target = {}
    for e in entries:
        tgt = e.get("target", "")
        if tgt == "*":
            # A wildcard resource (a tokenizer vocabulary, say) belongs in every
            # platform's lock — otherwise only the platform that happened to be
            # listed first would find its vocabulary.
            for t in known:
                by_target.setdefault(t, []).append(e)
            continue
        by_target.setdefault(tgt, []).append(e)

    if not verify_only:
        OUT.mkdir(parents=True, exist_ok=True)
    written = 0
    drift: list[str] = []
    for target, items in sorted(by_target.items()):
        if not target:
            continue
        resources = []
        for e in items:
            resources.append(
                {
                    "name": e.get("name", ""),
                    "version": e.get("version", ""),
                    "kind": "auto",
                    # A `url:` source carries a real, pinnable location; a
                    # `dir:`/`bundled` one does not. Only the former is copied.
                    "url": (
                        e.get("source", "")[4:]
                        if str(e.get("source", "")).startswith("url:")
                        else ""
                    ),
                    # A digest written in the manifest IS the pin; dropping it
                    # here made every lock look unpinned even when it was not.
                    "sha256": e.get("sha256", "") or "",
                    "size": int(e.get("size", 0) or 0),
                    "arch": "",
                    "dest": e.get("dest", e.get("name", "")),
                    "required": bool(e.get("required", False)),
                    "bundled": e.get("source", "") == "bundled",
                }
            )
        doc = {
            "_comment": (
                "Resolved runtime dependencies for this target. Empty url/sha256 "
                "mean NOT PINNED: allowed in the source ZIP, refused by a "
                "production build (CLOSE_REQUIRE_PINNED=1). Fill it with "
                "scripts/generate-runtime-lock.py once the artifacts exist."
            ),
            "schema": SCHEMA,
            "release": VERSION,
            "target": target,
            "runtime_dir": dirs.get(target, target),
            "resources": resources,
        }
        path = OUT / f"{target}.json"
        if verify_only:
            if not path.is_file():
                drift.append(f"{path}: missing (target {target} has manifest resources)")
                continue
            try:
                existing = json.loads(path.read_text())
            except json.JSONDecodeError as exc:
                drift.append(f"{path}: not valid JSON ({exc})")
                continue
            for line in diff_doc(existing, doc):
                drift.append(f"{path}: {line}")
            continue
        path.write_text(json.dumps(doc, indent=2) + "\n")
        written += 1
        print(f"wrote {path} ({len(resources)} resources)")

        if pins and target == only_target:
            ok = True
            for spec in pins:
                ok = apply_pin(doc, spec, url_prefix) and ok
            if not ok:
                return 1
            path.write_text(json.dumps(doc, indent=2) + "\n")
            print(f"updated {path}")
    if verify_only:
        stale = sorted({p.name for p in OUT.glob("*.json")} - {f"{t}.json" for t in by_target})
        for name in stale:
            drift.append(f"build/runtime-lock/{name}: no such target in build/targets.toml")
        if drift:
            for line in drift:
                print(f"DRIFT {line}", file=sys.stderr)
            print(
                f"FAIL: {len(drift)} lock/manifest disagreement(s). Run "
                f"scripts/generate-runtime-lock.py to regenerate, then re-pin.",
                file=sys.stderr,
            )
            return 1
        print(f"OK: {len(by_target)} lock file(s) agree with build/runtime-manifest.toml")
        return 0
    print(f"{written} lock file(s)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
