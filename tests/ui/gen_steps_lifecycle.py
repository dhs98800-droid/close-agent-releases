"""Steps for the REAL-BROWSER lifecycle acceptance (v3.0.6, I-78).

`close-gui/web/tests/lifecycle_browser.js` is a function body that expects
`page` in scope (it was written for the in-app Browser run_script action).
`tests/ui/run_acceptance.sh` drives WebKit and evaluates each step's `js` in the
PAGE, which is the same place the script wants to run — so this generator
extracts the body of its `page.evaluate(async () => { ... })` and emits it as one
step whose failure makes the acceptance run exit non-zero.

Nothing is rewritten: the assertions stay the file's own.
"""
import json
import os
import sys

ROOT = os.getcwd()
SRC = os.path.join(ROOT, "close-gui", "web", "tests", "lifecycle_browser.js")


def body_of(source: str) -> str:
    opened = source.find("page.evaluate(async () => {")
    if opened == -1:
        raise SystemExit("lifecycle_browser.js no longer wraps its body in page.evaluate")
    start = opened + len("page.evaluate(async () => {")
    marker = "return { ok: results.every((r) => r.ok), results };"
    end = source.find(marker, start)
    if end == -1:
        raise SystemExit("the report return line moved; update this generator")
    return source[start:end + len(marker)]


def main() -> None:
    with open(SRC, encoding="utf-8") as handle:
        body = body_of(handle.read())
    js = (
        "var __lifecycle = await (async function () {"
        + body
        + "})();\n"
        + "if (!__lifecycle.ok) {"
        + "  var bad = (__lifecycle.results || []).filter(function (r) { return !r.ok; });\n"
        + "  throw new Error(\"lifecycle_browser failed: \" + JSON.stringify(bad));\n"
        + "}\n"
        + "return { cases: (__lifecycle.results || []).length, ok: __lifecycle.ok };\n"
    )
    steps = [
        {
            "name": "lifecycle-browser",
            "js": js,
            "wait": 200,
            "shot": "30-lifecycle",
        }
    ]
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "tests", "ui", "steps_lifecycle.json")
    os.makedirs(os.path.dirname(out) or ".", exist_ok=True)
    with open(out, "w", encoding="utf-8") as handle:
        json.dump(steps, handle, ensure_ascii=False, indent=1)
    print("wrote", out)
    print("cases in the lifecycle script:", body.count("await test("))


if __name__ == "__main__":
    main()
