#!/usr/bin/env python3
"""Validate a universal macOS app and its architecture-specific runtime slices.

Core executables (app, CLI, Python and Ollama entry points) must contain both
arm64 and x86_64. Ollama's official distribution is different: Intel builds load
x86_64-only dylibs, while Apple Silicon builds use arm64-only `mlx_metal_*`
libraries. Those two explicit slice types are valid; every other thin Mach-O is
a release-blocking error. JSON evidence is optional but recommended for release.
"""

import argparse
import json
import os
import plistlib
import subprocess
import sys
from datetime import datetime, timezone

REQUIRED = {"arm64", "x86_64"}
OLLAMA_EXECUTABLES = {"ollama", "llama-server", "llama-quantize"}


MACHO_MAGICS = {
    b"\xfe\xed\xfa\xce", b"\xce\xfa\xed\xfe",  # Mach-O 32 (BE / LE)
    b"\xfe\xed\xfa\xcf", b"\xcf\xfa\xed\xfe",  # Mach-O 64 (BE / LE)
    b"\xca\xfe\xba\xbe", b"\xbe\xba\xfe\xca",  # universal fat (32-bit)
    b"\xca\xfe\xba\xbf", b"\xbf\xba\xfe\xca",  # universal fat (64-bit)
}


def is_macho(path):
    """Cheap magic check so non-Mach-O resources never spawn lipo."""
    try:
        with open(path, "rb") as handle:
            return handle.read(4) in MACHO_MAGICS
    except OSError:
        return False


def architectures(path):
    if not is_macho(path):
        return None
    result = subprocess.run(
        ["lipo", "-archs", path],
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    if result.returncode != 0:
        return None
    return set(result.stdout.split())


def classify(relative, archs, app_path):
    normalized = relative.replace(os.sep, "/")
    name = os.path.basename(normalized)
    # Ollama.app stores resources directly; Close Agent nests them under ollama/.
    official_ollama = os.path.basename(app_path).lower() == "ollama.app"
    ollama_dir = official_ollama or "/ollama/" in normalized
    metal_slice = ollama_dir and "/mlx_metal_" in normalized
    core_executable = (
        normalized.startswith("Contents/MacOS/")
        or normalized.startswith("Contents/Resources/close-cli/")
        or normalized.startswith("Contents/Resources/python/")
        or (ollama_dir and name in OLLAMA_EXECUTABLES)
    )
    if REQUIRED.issubset(archs):
        return "universal"
    if core_executable:
        return "invalid_core"
    if archs == {"x86_64"} and ollama_dir and not metal_slice:
        return "intel_runtime"
    if archs == {"arm64"} and metal_slice:
        return "apple_silicon_runtime"
    return "invalid_thin"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", help="Path to the .app bundle")
    parser.add_argument("--version", help="Required CFBundleShortVersionString")
    parser.add_argument("--json", dest="json_path", help="Write evidence JSON here")
    args = parser.parse_args()
    app = os.path.abspath(args.app)
    if not os.path.isdir(app):
        raise SystemExit(f"not an app bundle directory: {app}")

    actual_version = None
    if args.version:
        plist = os.path.join(app, "Contents", "Info.plist")
        with open(plist, "rb") as handle:
            actual_version = plistlib.load(handle).get("CFBundleShortVersionString")
        if actual_version != args.version:
            raise SystemExit(
                f"bundle version mismatch: expected {args.version}, got {actual_version}"
            )

    buckets = {
        "universal": [],
        "intel_runtime": [],
        "apple_silicon_runtime": [],
        "invalid_core": [],
        "invalid_thin": [],
    }
    for directory, _, files in os.walk(app):
        for name in files:
            path = os.path.join(directory, name)
            archs = architectures(path)
            if archs is None:
                continue
            relative = os.path.relpath(path, app)
            category = classify(relative, archs, app)
            buckets[category].append({"path": relative, "architectures": sorted(archs)})

    problems = buckets["invalid_core"] + buckets["invalid_thin"]
    report = {
        "app": app,
        "version": actual_version or args.version,
        "required_core_architectures": sorted(REQUIRED),
        "counts": {key: len(value) for key, value in buckets.items()},
        "files": buckets,
        "passed": bool(buckets["universal"]) and not problems,
        "checked_at": datetime.now(timezone.utc).isoformat(),
        "runtime_model": "fat core executables + Intel dylibs + Apple Silicon mlx_metal slices",
    }
    if args.json_path:
        destination = os.path.abspath(args.json_path)
        os.makedirs(os.path.dirname(destination), exist_ok=True)
        with open(destination, "w", encoding="utf-8") as handle:
            json.dump(report, handle, ensure_ascii=False, indent=2)
            handle.write("\n")

    if not buckets["universal"]:
        raise SystemExit("no universal core Mach-O files found; this is not a native universal app")
    if problems:
        for item in problems:
            print(f"INVALID ARCHITECTURE: {item['path']}: {' '.join(item['architectures'])}", file=sys.stderr)
        raise SystemExit(f"{len(problems)} Mach-O files violate the universal runtime contract")
    print(
        "PASS: {core} universal core files; {intel} Intel runtime slices; "
        "{metal} Apple Silicon runtime slices ({app})".format(
            core=len(buckets["universal"]),
            intel=len(buckets["intel_runtime"]),
            metal=len(buckets["apple_silicon_runtime"]),
            app=app,
        )
    )


if __name__ == "__main__":
    main()
