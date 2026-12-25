#!/usr/bin/env python3
"""Run Close Agent benchmarks and enforce the reviewed budgets.

    python3 benchmarks/run.py                      # ci profile, all cases
    python3 benchmarks/run.py --profile quick      # fewer iterations/smaller corpora
    python3 benchmarks/run.py --only first-request --only session-open
    python3 benchmarks/run.py --json out.json --html report.html
    python3 benchmarks/run.py --self-test          # structure + math, no binary

Each directory under benchmarks/ owns one measured user path and exposes
bench.py:run(ctx). The harness drives real product entry points (the close CLI
binary, the local close-gui HTTP server) against synthetic inputs generated in
a private temp directory. A case passes when its capability check is true AND
the median of its samples is within budgets.json entry budget_ms.

Exit: 0 all pass, 1 a case failed its capability or budget, 2 usage/setup error.
"""
from __future__ import annotations

import argparse
import html
import importlib.util
import json
import os
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))

from support import harness  # noqa: E402

BUDGETS = ROOT / "budgets.json"
REQUIRED_CASES = [
    "active-stream-reconnect",
    "agent-continuation",
    "conversation-fold",
    "first-request",
    "historical-image",
    "long-session-browser",
    "rightbar-drag-browser",
    "session-corpus",
    "session-open",
    "terminal-io",
    "tool-history-browser",
    "user-text",
    "web-startup",
]


def load_budgets():
    return json.loads(BUDGETS.read_text(encoding="utf-8"))


def case_dirs(only=None):
    out = []
    for d in sorted(ROOT.iterdir()):
        if not d.is_dir() or d.name in ("support", "__pycache__"):
            continue
        if only and d.name not in only:
            continue
        if (d / "bench.py").is_file():
            out.append(d)
    return out


def load_case(directory):
    path = directory / "bench.py"
    spec = importlib.util.spec_from_file_location("bench_" + directory.name.replace("-", "_"), path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def self_test():
    problems = []
    budgets = load_budgets()
    found = [d.name for d in case_dirs()]
    if sorted(found) != sorted(REQUIRED_CASES):
        problems.append(
            "benchmark directories %s do not match the reviewed 13-case matrix %s"
            % (sorted(found), sorted(REQUIRED_CASES))
        )
    for name in REQUIRED_CASES:
        d = ROOT / name
        for required in ("bench.py", "README.md", "README.zh.md", "README.i18n.yaml"):
            if not (d / required).is_file():
                problems.append("%s: missing %s" % (name, required))
        b = budgets.get(name)
        if not isinstance(b, dict):
            problems.append("%s: missing budgets.json entry" % name)
            continue
        if not isinstance(b.get("budget_ms"), (int, float)) or b["budget_ms"] <= 0:
            problems.append("%s: budget_ms must be a positive number" % name)
        if not isinstance(b.get("min_iters"), int) or b["min_iters"] < 1:
            problems.append("%s: min_iters must be a positive integer" % name)
    # statistics math must stay honest
    s = harness.summarize([4.0, 1.0, 3.0, 2.0])
    if s["median_ms"] != 2.5 or s["min_ms"] != 1.0 or s["count"] != 4:
        problems.append("harness.summarize math drifted: %r" % s)
    if harness.percentile([1, 2, 3, 4, 5], 95) != 5:
        problems.append("percentile(95) drifted")
    if abs(harness.summarize([1.0, 3.0])["median_ms"] - 2.0) > 1e-9:
        problems.append("median drifted")
    if len(harness.tiny_png()) < 50:
        problems.append("tiny_png fixture is empty")
    body, ctype = harness.multipart_body("file", "x.png", "image/png", b"abc")
    if b"abc" not in body or "boundary=" not in ctype:
        problems.append("multipart_body drifted")
    for p in problems:
        print("SELF-TEST FAIL: " + p)
    if problems:
        return 1
    print("self-test ok: %d benchmark dirs, %d budget entries, harness math checked" % (len(found), len(budgets)))
    return 0


def render_html(report):
    rows = []
    for c in report["cases"]:
        verdict = "PASS" if c["passed"] else "FAIL"
        cls = "ok" if c["passed"] else "bad"
        rows.append(
            "<tr><td>%s</td><td>%s</td><td>%s</td><td>%s</td><td>%s</td><td>%s</td><td>%s</td><td class='%s'>%s</td></tr>"
            % (
                html.escape(c["name"]),
                html.escape(c["unit"]),
                c["summary"]["median_ms"],
                c["summary"]["min_ms"],
                c["summary"]["p95_ms"],
                c["budget_ms"],
                html.escape(c["capability_detail"]),
                cls,
                verdict,
            )
        )
    return """<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Close Agent benchmark report</title>
<style>
body{font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;margin:24px;color:#111}
table{border-collapse:collapse;width:100%%;font-size:13px}
th,td{border:1px solid #ddd;padding:6px 8px;text-align:left;vertical-align:top}
th{background:#f5f5f5}
.ok{color:#0a7a2f;font-weight:600}.bad{color:#b00020;font-weight:600}
code{background:#f2f2f2;padding:1px 4px;border-radius:3px}
</style></head><body>
<h1>Close Agent benchmark report</h1>
<p>profile <code>%s</code> · binary <code>%s</code> · generated <code>%s</code> · %d/%d cases passed</p>
<table><thead><tr><th>case</th><th>measured path</th><th>median ms</th><th>min ms</th><th>p95 ms</th><th>budget ms</th><th>capability</th><th>verdict</th></tr></thead>
<tbody>%s</tbody></table>
</body></html>
""" % (
        html.escape(report["profile"]),
        html.escape(report["binary"]),
        html.escape(report["generated_at"]),
        report["passed"],
        report["total"],
        "\n".join(rows),
    )


def main(argv=None):
    ap = argparse.ArgumentParser(description="Close Agent benchmarks")
    ap.add_argument("--profile", choices=["quick", "ci", "full"], default="ci")
    ap.add_argument("--binary", default="")
    ap.add_argument("--only", action="append", default=[])
    ap.add_argument("--iters", type=int, default=0)
    ap.add_argument("--json", default="")
    ap.add_argument("--html", default="")
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--keep", action="store_true", help="keep the temporary workspace for inspection")
    ap.add_argument("--list", action="store_true")
    args = ap.parse_args(argv)

    if args.list:
        for d in case_dirs(args.only or None):
            print(d.name)
        return 0
    if args.self_test:
        return self_test()

    budgets = load_budgets()
    dirs = case_dirs(args.only or None)
    if not dirs:
        print("no benchmark cases selected", file=sys.stderr)
        return 2
    try:
        binary = harness.find_binary(ROOT.parent, args.binary or None)
    except FileNotFoundError as exc:
        print("benchmark setup error: %s" % exc, file=sys.stderr)
        return 2

    ctx = harness.Ctx(ROOT.parent, binary, profile=args.profile, iters_override=args.iters or None, keep=args.keep)
    results = []
    started = time.time()
    try:
        for d in dirs:
            name = d.name
            budget = budgets.get(name, {})
            budget_ms = float(budget.get("budget_ms", 0) or 0)
            scale = float(os.environ.get("CLOSE_BENCH_BUDGET_SCALE", "1") or "1")
            effective_budget = budget_ms * scale if budget_ms else 0.0
            t0 = time.perf_counter()
            try:
                module = load_case(d)
                res = module.run(ctx)
                samples = [float(x) for x in res.get("samples_ms", [])]
                summary = harness.summarize(samples)
                capability = bool(res.get("capability"))
                detail = str(res.get("capability_detail", ""))
                perf_ok = effective_budget <= 0 or summary["median_ms"] <= effective_budget
                min_iters = int(budget.get("min_iters", 1))
                # The quick profile is a smoke run: it relaxes the sample-count
                # floor, never the wall-clock budget. ci and full enforce both.
                required_iters = 1 if args.profile == "quick" else min_iters
                enough = summary["count"] >= required_iters
                passed = capability and perf_ok and enough
                if not enough:
                    detail = (detail + "; " if detail else "") + "only %d samples (< min_iters %d)" % (
                        summary["count"], required_iters
                    )
                if not perf_ok:
                    detail = (detail + "; " if detail else "") + "median %.3f ms > budget %.1f ms" % (
                        summary["median_ms"], effective_budget
                    )
                row = {
                    "name": name,
                    "unit": str(res.get("unit", "")),
                    "capability": capability,
                    "capability_detail": detail,
                    "samples_ms": samples,
                    "summary": summary,
                    "budget_ms": effective_budget,
                    "metrics": res.get("metrics", {}),
                    "passed": passed,
                    "elapsed_s": round(time.perf_counter() - t0, 3),
                }
            except Exception as exc:  # a crashing case is a failing case, never a silent skip
                row = {
                    "name": name,
                    "unit": "",
                    "capability": False,
                    "capability_detail": "error: %s: %s" % (type(exc).__name__, exc),
                    "samples_ms": [],
                    "summary": harness.summarize([]),
                    "budget_ms": effective_budget,
                    "metrics": {},
                    "passed": False,
                    "elapsed_s": round(time.perf_counter() - t0, 3),
                }
            results.append(row)
            print(
                "%-26s %-7s median=%9.3f ms  p95=%9.3f ms  budget=%8.1f ms  %s"
                % (
                    row["name"],
                    "PASS" if row["passed"] else "FAIL",
                    row["summary"]["median_ms"],
                    row["summary"]["p95_ms"],
                    row["budget_ms"],
                    row["capability_detail"],
                )
            )
            if not row["passed"]:
                print("   samples: %r" % row["samples_ms"])
    finally:
        ctx.close()

    passed = sum(1 for r in results if r["passed"])
    report = {
        "header": harness.CLOSE_HDR,
        "profile": args.profile,
        "binary": str(binary),
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "elapsed_s": round(time.time() - started, 3),
        "total": len(results),
        "passed": passed,
        "cases": results,
    }
    if args.json:
        Path(args.json).parent.mkdir(parents=True, exist_ok=True)
        Path(args.json).write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    if args.html:
        Path(args.html).parent.mkdir(parents=True, exist_ok=True)
        Path(args.html).write_text(render_html(report), encoding="utf-8")
    print("summary: %d/%d passed in %.1fs" % (passed, len(results), report["elapsed_s"]))
    return 0 if passed == len(results) else 1


if __name__ == "__main__":
    sys.exit(main())
