#!/usr/bin/env bash
# =============================================================================
# Close Agent 1.0.72 — package the ONE cross-platform source ZIP
# =============================================================================
#
#   bash scripts/package-source.sh [output-dir]
#
# Produces exactly one archive:
#
#   Close-Agent-Source-<version>.zip
#
# with a single top-level directory `Close-Agent-Source-<version>/` that builds
# EVERY supported platform. There is no per-platform source copy any more: the
# target differences live in
#
#   build/targets.toml                 target matrix
#   build/runtime-manifest.toml        runtime dependency list (fill-in points)
#   close-app/tauri.<os>.conf.json     platform bundle configuration
#   close-app/resources/platforms/…    per-target runtime payload
#
# Excluded from the ZIP: VCS metadata, build output, the resource cache and any
# staged runtime binaries (they are platform-specific and are described by the
# manifest instead).
# =============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(grep -m1 '^version' Cargo.toml | sed 's/.*"\(.*\)".*/\1/')"
OUT_DIR="${1:-$(dirname "$ROOT")}"
NAME="Close-Agent-Source-$VERSION"
ZIP="$OUT_DIR/$NAME.zip"

GRN=$'\033[32m'; OFF=$'\033[0m'
step() { printf '\n%s==> %s%s\n' "$GRN" "$*" "$OFF"; }

step "Packaging $NAME.zip (single cross-platform source archive)"
mkdir -p "$OUT_DIR"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/$NAME"

# ---- copy the tree, excluding things that must never ship -------------------
# v3.0: docs/v3/ holds engineering notes about THIS release (root-cause
# write-ups, the eighteen-defect status). The source package stays neutral:
# nothing that reads like a review document or a changelog. The same rule
# covers every CHANGELOG* and review-prompt file — they were previously
# filtered version by version, which is how fourteen CHANGELOG files ended up
# inside a package that is meant to be neutral.
# SCR-003: a linked worktree's .git is a FILE (a gitdir pointer), so the old
# --exclude '.git/' let it through, and .worktrees/ holds whole parallel
# checkouts. Neither belongs in a neutral source archive.
# v4.0.0: docs/v3/ (automation, protocol, install, sandbox approval,
# historical ledgers), docs/CAPABILITY-MATRIX.md and docs/CHANGELOG-4.0.0.md are
# linked from the shipped README/USER_MANUAL/docs index, so they ship too.
# Only the raw evidence logs stay development-tree-only.
rsync -a \
  --exclude '.git' \
  --exclude '.worktrees/' \
  --exclude 'target/' \
  --exclude 'node_modules/' \
  --exclude 'build/.cache/' \
  --exclude 'close-app/resources/build-info.json' \
  --exclude 'tests/ui/wkcheck' \
  --exclude 'close_bin_*' \
  --exclude 'docs/evidence/' \
  --exclude 'benchmarks/report.json' \
  --exclude 'benchmarks/report.html' \
  --exclude '.env' \
  --exclude '.env.*' \
  --exclude '*.pem' \
  --exclude '*.key' \
  --exclude 'close.toml' \
  --exclude '.DS_Store' \
  --exclude '*.pdb' \
  --exclude 'dist/' \
  --exclude 'Close-Agent-*.dmg' \
  --exclude 'Close-Agent-*.exe' \
  --exclude 'Close-Agent-*.zip' \
  --exclude '*.log' \
  --exclude '/CHANGELOG*.md' \
  --exclude 'REVIEW-PROMPT-*.md' \
  --exclude 'docs/UX-GAP.md' \
  --exclude 'docs/samples/tui-sample*' \
  --exclude 'docs/samples/tui-wordmark*' \
  --exclude 'REVIEW-PROMPT-*.md' \
  --exclude 'START-HERE.md' \
  --exclude 'FILL-IN-GUIDE.md' \
  --exclude 'PACKAGING.md' \
  --exclude 'archive/' \
  --exclude 'novel/' \
  --exclude 'docs/REVIEW-*.md' \
  --exclude 'docs/WORKSPACE-1.0.*.md' \
  --exclude 'docs/injection-verification-*.md' \
  --exclude 'docs/scroll-*' \
  --exclude 'docs/samples/' \
  --exclude 'docs/verify/' \
  --exclude 'docs/*-1.1.*.md' \
  --exclude 'docs/*-1.0.*.md' \
  ./ "$STAGE/$NAME/"

# ---- v4.5.0: public source archive documentation is English and vendor-name free ----
# The repository keeps historical/translated notes, but a neutral public source
# archive ships only English documentation with no competitor/vendor names
# (runtime UI localization resources under close-gui/web/ are not documentation
# and stay untouched). Required entry documents are kept and must pass the scan.
python3 - "$STAGE/$NAME" <<'PY'
import pathlib, re, sys
root = pathlib.Path(sys.argv[1])
KEEP = {
    "README.md", "CONTRIBUTING.md", "AGENT_ATLAS.md", "BUILD.md",
    "docs/README.md", "docs/RELEASE-FORMAT.md", "docs/CHANGELOG-5.1.0.md", "docs/CHANGELOG-5.1.1.md", "docs/CHANGELOG-5.2.0.md", "docs/CHANGELOG-5.2.1.md", "docs/CHANGELOG-5.2.2.md", "docs/CHANGELOG-5.3.0.md", "docs/CHANGELOG-5.3.1.md", "docs/ATELIER.md", "NOTICE.md",
}
CJK = re.compile(r"[\u3400-\u9fff]")
BRAND = re.compile(r"Anthropic|Claude|OpenAI|Gemini|DeepSeek|Qwen|Kimi|GLM|Codex", re.I)
removed = 0
for p in list(root.rglob("*.md")) + list(root.rglob("*.yaml")):
    rel = p.relative_to(root).as_posix()
    if rel in KEEP:
        s = p.read_text(encoding="utf-8")
        if CJK.search(s) or BRAND.search(s):
            raise SystemExit(f"required source doc is not English/vendor-free: {rel}")
        continue
    try:
        s = p.read_text(encoding="utf-8")
    except OSError:
        continue
    if p.name.endswith(".zh.md") or p.name.endswith(".i18n.yaml") or CJK.search(s) or BRAND.search(s):
        p.unlink()
        removed += 1
print("pruned %d non-English or vendor-named doc(s) from the public source archive" % removed)
PY

# ---- v1.1.22/v3.0.10: no review prompt survives the prune -------------------
# rsync matches patterns byte-for-byte, and a non-ASCII prefix differs in
# Unicode normalisation between Finder/macOS (NFD) and this script (NFC).
# v1.1.22 tried to bypass that with an explicit --include for a specific
# REVIEW-PROMPT-1.6.1.md file; that file does not exist in this tree
# and the include contradicted NEUTRAL_BANNED below (any hit would fail the
# package as non-neutral). The rule is now one-way: every review prompt and
# changelog is excluded, and NEUTRAL_BANNED is the backstop.
# v3.0 (boundary 3): the zip is ONE of the four deliverables, not all of them.
# The CHANGELOG and the review prompt ship as their own files, and this script
# used to copy them INTO the package — which made the "neutral source archive"
# carry a changelog and a review document. The rule now runs the other way:
# the package must not contain any of them.
NEUTRAL_BANNED='CHANGELOG|REVIEW-PROMPT|HANDOFF|START-HERE'
if ls "$STAGE/$NAME/" | grep -Eq "$NEUTRAL_BANNED"; then
  printf 'ERROR: the source package is not neutral; it carries:%s\n' \
    "$(ls "$STAGE/$NAME/" | grep -E "$NEUTRAL_BANNED" | tr '\n' ' ')" >&2
  exit 1
fi
# The public entry documents and licenses must be there.
for f in README.md CONTRIBUTING.md AGENT_ATLAS.md BUILD.md LICENSE LICENSE-MIT LICENSE-APACHE; do
  if [ ! -f "$STAGE/$NAME/$f" ]; then
    printf 'ERROR: %s is missing from the package\n' "$f" >&2
    exit 1
  fi
done

# ---- v3.0.6 (BLD-004): the package carries no RESOLVED download ---------------
# build/runtime-lock/<target>.json is the fetch recipe: url, size, sha256. A
# release machine needs it filled in; a neutral source package must not have it
# (scripts/verify-source-package.py refuses a package that carries a resolved
# url or sha256, and an address that resolves to somebody's upload is not part of
# a neutral tree). Emptying it HERE keeps both statements true - and it is what
# makes pinning for a release compatible with shipping a neutral ZIP. Before
# this step existed, the two rules only coexisted while nobody had pinned
# anything: the first real pin made the source package fail its own gate.
python3 - "$STAGE/$NAME" <<'PY'
import glob, json, os, sys
root = sys.argv[1]
n = 0
for path in sorted(glob.glob(os.path.join(root, "build", "runtime-lock", "*.json"))):
    with open(path, encoding="utf-8") as fh:
        doc = json.load(fh)
    for r in doc.get("resources", []):
        r["url"] = ""
        r["sha256"] = ""
        r["size"] = 0
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(doc, fh, indent=2)
        fh.write(chr(10))
    n += 1
print("emptied %d runtime lock(s) for the neutral package" % n)
PY

# ---- v1.0.130: never silently swallow a stray file -------------------------
# python/ and cli/ are rebuilt as placeholders below. Without this guard an
# unexpected file (a leaked payload, a stray binary) would simply vanish during
# packaging, and the ZIP would look clean while the tree was not. Fail loudly.
py_dir="$STAGE/$NAME/close-app/resources/python"
if [ -d "$py_dir" ]; then
  for entry in "$py_dir"/*; do
    [ -e "$entry" ] || continue
    if [ -d "$entry" ]; then continue; fi
    base="$(basename "$entry")"
    case "$base" in
      python*|README*|HANDOFF*) ;;
      *) printf 'ERROR: unexpected file in resources/python: %s
' "$base" >&2
         printf '       python/ is rebuilt as a placeholder; remove it or stage it via the manifest.
' >&2
         exit 1 ;;
    esac
  done
fi

cli_dir="$STAGE/$NAME/close-app/resources/cli"
if [ -d "$cli_dir" ]; then
  for entry in "$cli_dir"/*; do
    [ -e "$entry" ] || continue
    base="$(basename "$entry")"
    case "$base" in
      # install.json is written by build.sh next to the binaries (it records
      # the installed .app path for `close app`); it is build output too.
      close|close-mcp|close.exe|close-mcp.exe|install.json|README*) ;;
      *) printf 'ERROR: unexpected file in resources/cli: %s
' "$base" >&2
         printf '       cli/ is build output; remove it before packaging.
' >&2
         exit 1 ;;
    esac
  done
fi

# ---- staged runtime resources are generated output, not source -------------
# The staging directories must still EXIST: `close-app/tauri.conf.json` lists
# them as bundle resources, and `tauri-build` fails the crate build when a
# declared resource path is missing. So each one keeps a tiny marker file — a
# fresh checkout can `cargo check --workspace` without any binaries, and
# build.sh / build.ps1 replace the contents before bundling.
for d in python webview2; do
  rm -rf "$STAGE/$NAME/close-app/resources/$d"
  mkdir -p "$STAGE/$NAME/close-app/resources/$d"
  cat > "$STAGE/$NAME/close-app/resources/$d/README-staged.md" <<'MARKER'
Staged at build time by build.sh / build.ps1. Do not edit.

This directory only exists so that `tauri.conf.json` can reference it in a fresh
checkout. `build.sh --check` (or `build.ps1 -Check`) tells you what to put here;
see build/runtime-manifest.toml.
MARKER
done

# Tokenizer vocabularies are vendor data files (7+ MB each). The directory must
# still exist because tauri.conf.json lists it as a bundle resource, but the
# vocabularies themselves are fetched and SHA-256-verified like any other
# payload — see the `tokenizer-deepseek` entry in build/runtime-manifest.toml.
if [ -d "$STAGE/$NAME/close-app/resources/tokenizers" ]; then
  for d in "$STAGE/$NAME"/close-app/resources/tokenizers/*/; do
    [ -d "$d" ] || continue
    find "$d" -mindepth 1 -maxdepth 1 ! -name 'README.md' -exec rm -rf {} + 2>/dev/null || true
  done
fi

# Per-target runtime payloads: keep the documentation, drop the binaries.
# They are platform-specific, hundreds of megabytes, and described by the
# manifest instead — that is the whole reason the ZIP can be platform-neutral.
for d in "$STAGE/$NAME"/close-app/resources/platforms/*/; do
  [ -d "$d" ] || continue
  find "$d" -mindepth 1 -maxdepth 1 ! -name 'README.md' -exec rm -rf {} + 2>/dev/null || true
done

# CLI binaries are build output. Keep empty placeholders under both naming
# schemes so that `cargo check --workspace` works before any build, then
# build.sh / build.ps1 overwrite them with the real binaries.
rm -rf "$STAGE/$NAME/close-app/resources/cli"
mkdir -p "$STAGE/$NAME/close-app/resources/cli"
for n in close close-mcp close.exe close-mcp.exe; do
  : > "$STAGE/$NAME/close-app/resources/cli/$n"
done
cat > "$STAGE/$NAME/close-app/resources/cli/README-staged.txt" <<'MARKER'
The close / close-mcp binaries here are BUILD OUTPUT.

Placeholders are shipped so `cargo check --workspace` works in a fresh checkout.
`build.sh` / `build.ps1` overwrite them with the real binaries before bundling,
so never rely on the files you find here in the source archive.
MARKER

# ---- executable bits -------------------------------------------------------
chmod +x "$STAGE/$NAME/build.sh" 2>/dev/null || true
for f in "$STAGE/$NAME"/scripts/*.sh; do chmod +x "$f" 2>/dev/null || true; done

# ---- zip (stable, no extended attributes, UTF-8 filenames) ----------------
# v1.0.106: macOS `/usr/bin/zip` does NOT set the UTF-8 general-purpose flag on
# non-ASCII entry names, so the three Chinese-titled docs extracted as mojibake
# on Windows/Linux (and even macOS `unzip -l` disagreeing with Finder). Python's
# zipfile sets that flag, so the archive is portable everywhere. Sorted order and
# preserved executable bits keep the archive reproducible and runnable.
rm -f "$ZIP"
python3 - "$STAGE" "$NAME" "$ZIP" <<'PYZIP'
import os, sys, stat, time, zipfile

stage, name, out = sys.argv[1], sys.argv[2], sys.argv[3]
root = os.path.join(stage, name)
items = []
for dirpath, dirnames, filenames in os.walk(root):
    dirnames.sort()
    for d in dirnames:
        full = os.path.join(dirpath, d)
        items.append((os.path.relpath(full, stage) + "/", full, True))
    for f in sorted(filenames):
        full = os.path.join(dirpath, f)
        items.append((os.path.relpath(full, stage), full, False))
items.sort(key=lambda t: t[0])

with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
    for arcname, full, is_dir in items:
        if is_dir:
            info = zipfile.ZipInfo(arcname)
            info.external_attr = (0o40755 << 16) | 0x10
            zf.writestr(info, b"")
            continue
        st = os.stat(full)
        info = zipfile.ZipInfo(arcname, time.localtime(st.st_mtime)[:6])
        info.compress_type = zipfile.ZIP_DEFLATED
        mode = stat.S_IMODE(st.st_mode)
        info.external_attr = mode << 16
        with open(full, "rb") as fh:
            zf.writestr(info, fh.read())
print(f"  wrote {len(items)} entries with UTF-8 names")
PYZIP

# A source archive is a deliverable only if it is neutral and still contains
# explicit dependency fill-in points for the next maintainer.
python3 scripts/verify-source-package.py "$ZIP"

step "Result"
printf '  %s  (%s)\n' "$ZIP" "$(du -h "$ZIP" | cut -f1)"
printf '  entries: %s\n' "$(unzip -l "$ZIP" | tail -1 | awk '{print $2}')"
printf '  top-level dir: %s\n' "$(unzip -Z1 "$ZIP" | head -1 | cut -d/ -f1)"
