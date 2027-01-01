#!/usr/bin/env python3
"""Engineering-depth red probe.

Checks that a source tree actually carries the depth deliverables (CI workflow
matrix, English-only documentation, one built-in language plus a public
dictionary interface, benchmarks, terminal catalogue) and, when --binary is
given, that the compiled close CLI answers in English whatever the environment
locale says. Run it against a git-archive baseline to see it red, then against
the fixed tree/binary to see it green.

Usage: python3 scripts/qa/v32_depth_probe.py --root TREE [--binary CLOSE]
Exit: 0 all checks pass, 1 any check fails.
"""
import argparse
import glob
import json
import os
import pathlib
import re
import subprocess
import sys

WORKFLOWS = [
    "ci.yml", "e2e.yml", "sandbox.yml", "package-smoke.yml", "release.yml",
    "cross-platform.yml", "bench.yml", "i18n-docs.yml", "build-macos.yml",
    "build-windows.yml",
]
BENCHMARKS = [
    "first-request", "session-open", "session-corpus", "conversation-fold",
    "long-session-browser", "tool-history-browser", "user-text", "terminal-io",
    "agent-continuation", "active-stream-reconnect", "web-startup",
    "historical-image", "rightbar-drag-browser",
]


def run_bare(binary, env_extra):
    env = dict(os.environ)
    env.pop("CLOSE_LANG", None)
    env.pop("LC_ALL", None)
    env.pop("LC_MESSAGES", None)
    env["LANG"] = "C.UTF-8"
    env["NO_COLOR"] = "1"
    env["CLOSE_CODE_HOME"] = "/tmp/close-v32-probe/home"
    env["CLOSE_CODE_DATA_DIR"] = "/tmp/close-v32-probe/data"
    env.update(env_extra)
    p = subprocess.run([binary], stdin=subprocess.DEVNULL, capture_output=True, text=True, env=env, timeout=30)
    return p.returncode, p.stdout, p.stderr


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", required=True)
    ap.add_argument("--binary", default="")
    ap.add_argument("--json", default="")
    args = ap.parse_args()
    root = pathlib.Path(args.root).resolve()
    checks = []

    def add(name, ok, detail):
        checks.append({"name": name, "ok": bool(ok), "detail": detail})

    # 1. workflow matrix parses and has the v3.2 set
    wf_dir = root / ".github" / "workflows"
    wf_files = sorted(p.name for p in wf_dir.glob("*.yml")) if wf_dir.is_dir() else []
    valid = 0
    invalid = []
    try:
        import yaml
    except Exception:
        yaml = None
    if yaml is not None:
        for name in wf_files:
            try:
                doc = yaml.safe_load((wf_dir / name).read_text(encoding="utf-8"))
                if isinstance(doc, dict) and doc.get("jobs"):
                    valid += 1
                else:
                    invalid.append(name)
            except Exception:
                invalid.append(name)
    add("workflows_parse", yaml is not None and valid == len(wf_files) and len(wf_files) >= 8 and not invalid,
        "valid=%d total=%d invalid=%s" % (valid, len(wf_files), invalid))
    missing_wf = [w for w in WORKFLOWS if w not in wf_files]
    add("workflow_matrix_complete", not missing_wf, "missing=%s" % missing_wf)

    # 2. the repository is English-only: no bilingual document pairs are left
    leftovers = []
    for base in ("docs", "benchmarks", "."):
        d = root if base == "." else root / base
        if not d.is_dir():
            continue
        for pattern in ("*.zh.md", "*.i18n.yaml"):
            for path in d.rglob(pattern):
                rel = path.relative_to(root)
                if any(part in ("evidence", "v3", "samples", ".git", "target") for part in rel.parts):
                    continue
                leftovers.append(rel.as_posix())
    add("no_bilingual_docs", not leftovers, "leftovers=%s" % leftovers[:3])

    # 3. one built-in language plus the public dictionary interface
    locale_files = sorted(p.name for p in (root / "close-gui" / "web").glob("i18n-*.js"))
    manifest = root / "close-gui" / "i18n.manifest.json"
    manifest_codes = []
    if manifest.is_file():
        try:
            manifest_codes = [entry.get("code") for entry in json.loads(
                manifest.read_text(encoding="utf-8")).get("locales", [])]
        except Exception:
            manifest_codes = []
    add("one_built_in_language", not locale_files and manifest_codes == ["en"],
        "overlays=%s manifest=%s" % (locale_files, manifest_codes))
    english_dict = root / "close-gui" / "web" / "lang" / "en.json"
    add("english_dictionary", english_dict.is_file(), "path=%s" % english_dict)
    docs_i18n = root / "docs" / "i18n.md"
    add("dictionary_schema_doc", docs_i18n.is_file(), "path=%s" % docs_i18n)

    # 4. benchmarks
    bench_dirs = [b for b in BENCHMARKS if (root / "benchmarks" / b / "bench.py").is_file()]
    add("benchmarks_matrix", len(bench_dirs) == len(BENCHMARKS) and (root / "benchmarks" / "run.py").is_file(),
        "present=%d/%d run.py=%s" % (len(bench_dirs), len(BENCHMARKS), (root / "benchmarks" / "run.py").is_file()))

    # 5. terminal catalogue and the shared dictionary store
    i18n = root / "close-cli" / "src" / "i18n.rs"
    terminal_catalog = root / "close-cli" / "src" / "i18n" / "en.json"
    ok_i18n = (
        i18n.is_file()
        and terminal_catalog.is_file()
        and "Lang::En" in i18n.read_text(encoding="utf-8")
        and not re.search(r"Lang::(Zh|Ja|Ko|De|Fr|Es|Pt|Ru)\b", i18n.read_text(encoding="utf-8"))
    )
    add("cli_english_catalogue", ok_i18n, "path=%s catalog=%s" % (i18n.is_file(), terminal_catalog.is_file()))

    # 6. local-only audit (no cloud accounts/sync/exclusive providers)
    audit_script = root / "scripts" / "local-only-audit.py"
    if audit_script.is_file():
        ap = subprocess.run([sys.executable, str(audit_script), str(root)], capture_output=True, text=True, timeout=60)
        detail = (ap.stdout.strip().splitlines() or ["no output"])[0]
        add("local_only_audit", ap.returncode == 0, "exit=%d %s" % (ap.returncode, detail))
    else:
        add("local_only_audit", False, "scripts/local-only-audit.py is missing")

    # 6. binary language behaviour: the CLI answers in English whatever the
    #    environment locale asks for.
    if args.binary:
        if not pathlib.Path(args.binary).is_file():
            add("cli_language_binary", False, "binary not found: %s" % args.binary)
        else:
            code0, _, err0 = run_bare(args.binary, {})
            code_ja, _, err_ja = run_bare(args.binary, {"CLOSE_LANG": "ja"})
            code_de, _, err_de = run_bare(args.binary, {"LC_ALL": "de_DE.UTF-8"})
            ok = (
                code0 == 2 and "no subcommand" in err0
                and code_ja == 2 and "no subcommand" in err_ja
                and code_de == 2 and "no subcommand" in err_de
            )
            add("cli_language_binary", ok, "default=%r ja=%r de=%r" % (
                "no subcommand" in err0, "no subcommand" in err_ja, "no subcommand" in err_de))

    passed = sum(1 for c in checks if c["ok"])
    for c in checks:
        print("%s %-26s %s" % ("PASS" if c["ok"] else "FAIL", c["name"], c["detail"]))
    print("summary: %d/%d checks passed" % (passed, len(checks)))
    if args.json:
        pathlib.Path(args.json).write_text(json.dumps({"root": str(root), "binary": args.binary, "passed": passed, "total": len(checks), "checks": checks}, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return 0 if passed == len(checks) else 1


if __name__ == "__main__":
    sys.exit(main())
