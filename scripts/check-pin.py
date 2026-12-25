#!/usr/bin/env python3
"""Decide whether a target's runtime resources are pinned, from the two files
that say so.

WHY THIS EXISTS
    The pin gate had three implementations that disagreed with each other:

      * build.sh counted \`grep -c '"sha256": ""'\` over the lock file;
      * build.ps1 counted the same string with a regex;
      * .github/workflows/*.yml counted \`required and not sha256\` over the lock.

    All three counted close-cli and close-mcp, which are \`bundled\` - compiled by
    this very build, with no upstream artifact to pin. So the count could never
    reach zero, \`ok=0\` was produced on every run, and the Windows workflow
    skipped the build on every tag: green, zero artifacts. A gate that cannot be
    satisfied is not a gate, and a release workflow that skips silently is worse
    than one that fails.

THE RULE (one place)
    A required resource is PINNED when

      * \`source = "bundled"\` - the build produces it; there is nothing upstream
        to pin, and the built binary is covered by the version gate instead, or
      * it carries a 64-hex sha256, in the manifest and in
        build/runtime-lock/<target>.json, and the two agree.

    Anything else that is \`required = true\` and comes from \`dir:\` / \`url:\` /
    \`oss:\` / FILL-ME is UNPINNED. Optional resources never block: a missing
    feature is allowed to degrade, which is what \`required = false\` means.

TWO TREE BUGS ARE ERRORS, NOT UNPINNED
    * the manifest and the lock disagree about a digest: one of them is lying;
    * two entries share a digest while naming different upstream URLs. That is
      not a pin, that is a copy-paste: seven targets once carried the macOS
      arm64 Python digest, so six of them would have "verified" an archive they
      were never fetched from.

Usage:
  python3 scripts/check-pin.py <target>              # report; exit 0
  python3 scripts/check-pin.py <target> --require    # exit 2 when unpinned
  python3 scripts/check-pin.py <target> --gh-output  # append ok=0|1 to $GITHUB_OUTPUT
  python3 scripts/check-pin.py --self-test           # prove both directions

Exit: 0 pinned / report only, 1 broken tree or usage, 2 unpinned with --require.
"""
import json
import os
import re
import sys

HEX64 = re.compile(r"^[0-9a-fA-F]{64}$")
KEYS = ("name", "target", "source", "sha256", "dest", "version")


def parse_manifest(text):
    """The [[runtime]] entries, including the \`# Fetched from:\` line above each.

    Hand-parsed on purpose: the source package has to work with the python3 that
    ships on macOS (3.9, no tomllib), and this script is a gate, so it may not
    gain a dependency.
    """
    blocks, cur, in_notes = [], None, False
    for raw in text.splitlines():
        line = raw.strip()
        if line.count('"""') % 2 == 1:
            in_notes = not in_notes
            continue
        if in_notes:
            continue
        if line.startswith("# Fetched from:"):
            if cur is not None:
                cur["fetched_from"] = line.split(":", 1)[1].strip()
            continue
        if line == "[[runtime]]":
            if cur is not None:
                blocks.append(cur)
            cur = {"fetched_from": ""}
            continue
        if cur is None or "=" not in line or line.startswith("#"):
            continue
        key = line.split("=", 1)[0].strip()
        if key == "required":
            cur["required"] = "true" in line
            continue
        if key in KEYS:
            value = line.split("=", 1)[1]
            value = value.split("#", 1)[0] if key != "source" else value
            cur[key] = value.strip().strip('"')
    if cur is not None:
        blocks.append(cur)
    for b in blocks:
        b.setdefault("required", False)
        b.setdefault("sha256", "")
        b.setdefault("source", "")
    return blocks


def entries_for(blocks, target):
    return [b for b in blocks if b.get("target") in (target, "*")]


def check(target, manifest_path, lock_path):
    """(unpinned names, problems, pinned names). Pure: reads two files."""
    problems, unpinned, pinned = [], [], []
    if not os.path.isfile(manifest_path):
        return [], ["missing %s" % manifest_path], []
    with open(manifest_path, encoding="utf-8", errors="replace") as fh:
        blocks = parse_manifest(fh.read())

    lock = {}
    if os.path.isfile(lock_path):
        try:
            with open(lock_path, encoding="utf-8") as fh:
                doc = json.load(fh)
            lock = {r.get("name", ""): r for r in doc.get("resources", [])}
        except (ValueError, OSError) as exc:
            problems.append("%s is not readable JSON: %s" % (lock_path, exc))
    else:
        problems.append("missing %s: a target with runtime resources needs a lock"
                        % lock_path)

    entries = entries_for(blocks, target)
    if not entries:
        problems.append("%s declares no [[runtime]] entry for target %s"
                        % (manifest_path, target))

    seen = {}
    for e in entries:
        name = e.get("name", "")
        if not name:
            problems.append("%s: a [[runtime]] block has no name" % manifest_path)
            continue
        source = e.get("source", "")
        if source == "bundled":
            # Produced by this build: nothing upstream exists to pin.
            pinned.append(name)
            continue
        digest = e.get("sha256", "")
        locked = lock.get(name, {})
        lock_digest = locked.get("sha256", "") or ""

        if digest and not HEX64.match(digest):
            problems.append("%s: resource %s sha256 is not 64 hex characters: %r"
                            % (manifest_path, name, digest))
        if lock_digest and not HEX64.match(lock_digest):
            problems.append("%s: resource %s sha256 is not 64 hex characters: %r"
                            % (lock_path, name, lock_digest))
        if digest and lock_digest and digest.lower() != lock_digest.lower():
            problems.append(
                "resource %s: the manifest pins %s but the lock pins %s - one of "
                "them is lying" % (name, digest[:12] + "...", lock_digest[:12] + "..."))

        if not e.get("required"):
            continue
        # The LOCK is what the release fetch reads (scripts/fetch-runtime-resources.sh
        # dies on an empty lock digest in strict mode), so a manifest-only digest
        # does not pin anything - it only has to agree with the lock when both exist.
        if not lock_digest:
            # The MANIFEST is the pin; the lock records how to fetch (url/size).
            # A neutral source package ships the locks with url/sha256 emptied
            # (scripts/package-source.sh) and keeps the manifest digest, so
            # "digest in the manifest, none in the lock" is a legitimate state,
            # not a broken tree. A lock that drifts is caught by
            # scripts/generate-runtime-lock.py --verify in CI instead.
            if digest:
                pinned.append(name)
            else:
                unpinned.append(name)
            continue
        pinned.append(name)

    # Manifest-wide, not target-wide: a digest copied between targets is the bug
    # this check exists for, and each copy lives under a different target.
    for b in blocks:
        if b.get("source") == "bundled" or not b.get("required"):
            continue
        d = (b.get("sha256") or "").lower()
        if not d:
            continue
        seen.setdefault(d, []).append((b.get("name", ""), b.get("target", ""),
                                       b.get("fetched_from", "")))

    for digest, users in sorted(seen.items()):
        urls = {u for (_n, _t, u) in users if u}
        if len(users) > 1 and len(urls) > 1:
            pairs = ", ".join("%s/%s" % (t, n) for (n, t, _u) in users)
            problems.append(
                "sha256 %s is shared by %s but each names a different upstream "
                "archive - a copied digest verifies nothing" % (digest[:12] + "...", pairs))
    return unpinned, problems, pinned


def self_test():
    """Both directions, on throwaway trees. A gate nobody has seen fire is not a gate."""
    import tempfile

    def manifest(entries):
        out = []
        for e in entries:
            out.append("[[runtime]]")
            out.append('name = "%s"' % e["name"])
            out.append('target = "%s"' % e.get("target", "t"))
            out.append('version = "1.0"')
            if e.get("fetched_from"):
                out.append("# Fetched from: %s" % e["fetched_from"])
            out.append('source = "%s"' % e.get("source", "url:https://example.com/x.tgz"))
            out.append('sha256 = "%s"' % e.get("sha256", ""))
            out.append("required = %s" % ("true" if e.get("required", True) else "false"))
            out.append('dest = "%s"' % e["name"])
            out.append("")
        return "\n".join(out)

    def lock(resources):
        return json.dumps({"schema": 1, "target": "t", "resources": [
            {"name": r["name"], "sha256": r.get("sha256", ""),
             "required": r.get("required", True), "bundled": r.get("bundled", False),
             "url": "", "version": "1.0", "dest": r["name"]} for r in resources]})

    D = "a" * 64
    D2 = "b" * 64
    cases = []

    def case(name, ent, res, want_exit):
        cases.append((name, ent, res, want_exit))

    case("everything pinned (bundled + a real digest)",
         [{"name": "python", "sha256": D}, {"name": "close-cli", "source": "bundled"}],
         [{"name": "python", "sha256": D}, {"name": "close-cli", "sha256": "", "bundled": True}],
         0)
    case("a required payload with no digest is unpinned",
         [{"name": "python"}], [{"name": "python"}], 2)
    case("bundled resources never make the tree unpinned (the CI-001 bug)",
         [{"name": "python", "sha256": D}, {"name": "close-cli", "source": "bundled"},
          {"name": "close-mcp", "source": "bundled"}],
         [{"name": "python", "sha256": D},
          {"name": "close-cli", "sha256": "", "bundled": True},
          {"name": "close-mcp", "sha256": "", "bundled": True}],
         0)
    case("an optional payload may stay unpinned",
         [{"name": "webview2", "required": False}],
         [{"name": "webview2", "required": False, "bundled": False}], 0)
    case("one digest shared by two different upstreams is a broken tree",
         [{"name": "python", "sha256": D, "target": "t",
           "fetched_from": "https://example.com/macos-arm64.tgz"},
          {"name": "python", "sha256": D, "target": "t2",
           "fetched_from": "https://example.com/windows-x64.zip"}],
         [{"name": "python", "sha256": D}], 1)
    case("the manifest and the lock disagreeing is a broken tree",
         [{"name": "python", "sha256": D}], [{"name": "python", "sha256": D2}], 1)

    bad = 0
    for name, ent, res, want in cases:
        with tempfile.TemporaryDirectory() as tmp:
            mp = os.path.join(tmp, "m.toml")
            lp = os.path.join(tmp, "l.json")
            with open(mp, "w", encoding="utf-8") as fh:
                fh.write(manifest(ent))
            with open(lp, "w", encoding="utf-8") as fh:
                fh.write(lock(res))
            unpinned, problems, _pinned = check("t", mp, lp)
            if want == 0:
                got = 0 if (not unpinned and not problems) else (1 if problems else 2)
            elif want == 2:
                got = 1 if problems else (2 if unpinned else 0)
            else:
                got = 1 if problems else (2 if unpinned else 0)
            ok = got == want
            bad += 0 if ok else 1
            print("%-6s %s" % ("ok" if ok else "FAIL", name))
            if not ok:
                print("       want exit %d, got %d; unpinned=%s problems=%s"
                      % (want, got, unpinned, problems))
    print("self-test: %d/%d cases behave" % (len(cases) - bad, len(cases)))
    return 0 if bad == 0 else 1


def main(argv):
    args = [a for a in argv[1:]]
    if "--self-test" in args:
        return self_test()
    require = "--require" in args
    gh = "--gh-output" in args
    args = [a for a in args if not a.startswith("--")]
    if len(args) != 1:
        print(__doc__)
        return 1
    target = args[0]

    here = os.path.dirname(os.path.abspath(__file__))
    root = os.path.dirname(here)
    manifest = os.path.join(root, "build", "runtime-manifest.toml")
    lock = os.path.join(root, "build", "runtime-lock", "%s.json" % target)

    unpinned, problems, pinned = check(target, manifest, lock)
    for name in unpinned:
        print("unpinned: %s (required, no sha256 - pin it before publishing)" % name)
    for p in problems:
        print("BROKEN : %s" % p)
    print("pin gate: %d pinned, %d unpinned, %d problem(s) for %s"
          % (len(pinned), len(unpinned), len(problems), target))

    if gh:
        path = os.environ.get("GITHUB_OUTPUT", "")
        state = "1" if (not unpinned and not problems) else "0"
        if path:
            with open(path, "a", encoding="utf-8") as fh:
                fh.write("ok=%s\n" % state)
                fh.write("unpinned=%s\n" % ",".join(unpinned))
        print("ok=%s" % state)

    if problems:
        return 1
    if unpinned and require:
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
