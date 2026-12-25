#!/usr/bin/env python3
"""Audit .github/workflows: every workflow parses, is documented, and only calls
things that exist in this tree.

A CI matrix is engineering depth only while every entry can actually run. The
usual rot is silent: a renamed script leaves a workflow green (step skipped) or
red for the wrong reason; an action pinned to @main changes under the repo; a
new workflow lands without a row in .github/README.md.

Checks (all lexical, no network, no build):
  1. every *.yml/*.yaml under .github/workflows parses as a mapping with
     name + on + jobs;
  2. every job has runs-on (or uses) and >= 1 step; every step has uses or run;
  3. every `uses:` action is pinned to an immutable-looking ref (tag/version or
     SHA), never a moving branch such as main/master, and local ./ actions exist;
  4. every repo path referenced by a run step (scripts/..., benchmarks/...,
     tests/..., build.sh, build.ps1, close-core/..., close-gui/..., ...) exists;
  5. every workflow filename appears in .github/README.md and the README names
     no workflow that does not exist;
  6. job ids are unique within a workflow and workflow names unique across files.

Usage: python3 scripts/workflow-audit.py [repo-root] [--json]
Exit: 0 clean, 1 drift, 2 unreadable/missing PyYAML.
"""
import json
import pathlib
import re
import sys

try:
    import yaml
except Exception as exc:  # pragma: no cover - environment problem
    sys.stderr.write("workflow-audit: PyYAML is required (%s)\n" % exc)
    sys.exit(2)

WORKFLOW_DIR = pathlib.Path(".github") / "workflows"
README = pathlib.Path(".github") / "README.md"
# Repo-root entries a run step may reference. Only paths that start with one of
# these are checked; runtime paths like ~/.close-code or /tmp are not repo paths.
REPO_ROOTS = (
    "scripts/", "benchmarks/", "tests/", "evals/", "skills/", "tools/",
    "close-app/", "close-cli/", "close-core/", "close-gui/", "close-mcp/",
    "close-lsp/", "close-plugins/", "close-runtime/", "close-microkernel/",
    "close-abi/", "close-app-server/", "close-dist/", "examples/", "build/",
    "docs/", ".github/", "Cargo.toml", "Cargo.lock", "build.sh", "build.ps1",
)
# Tokens that are not paths even though they look like one after shell words.
PATH_TOKEN = re.compile(r"[A-Za-z0-9_.\-/]*(?:scripts|benchmarks|tests|evals|skills|tools|build|close-[a-z-]+|examples|docs|Cargo\.(?:toml|lock))[A-Za-z0-9_.\-/]*")
MOVING_REFS = {"main", "master", "HEAD", "latest", "nightly", "canary"}


class Unreadable(Exception):
    pass


def tracked_workflows(root):
    wf = root / WORKFLOW_DIR
    if not wf.is_dir():
        raise Unreadable(f"{WORKFLOW_DIR} is missing")
    files = sorted(p for p in wf.iterdir() if p.suffix in (".yml", ".yaml") and p.is_file())
    if not files:
        raise Unreadable(f"{WORKFLOW_DIR} has no workflow files")
    return files


def load(path):
    try:
        doc = yaml.safe_load(path.read_text(encoding="utf-8"))
    except Exception as exc:
        raise Unreadable(f"{path}: invalid YAML: {exc}")
    if not isinstance(doc, dict):
        raise Unreadable(f"{path}: top level must be a mapping")
    return doc


def triggers(doc):
    # PyYAML (YAML 1.1) reads a bare `on:` key as boolean True.
    return doc.get("on", doc.get(True))


def normalize_triggers(t):
    if t is None:
        return []
    if isinstance(t, str):
        return [t]
    if isinstance(t, list):
        return [str(x) for x in t]
    if isinstance(t, dict):
        return [str(x) for x in t.keys()]
    return []


def check_uses(uses, problems, where):
    if not isinstance(uses, str) or not uses.strip():
        problems.append(f"{where}: uses must be a non-empty string")
        return
    if uses.startswith("./"):
        return  # local composite/reusable action, checked by existence elsewhere
    if "@" not in uses:
        problems.append(f"{where}: action {uses!r} is unpinned (no @ref)")
        return
    name, ref = uses.rsplit("@", 1)
    if not name or not ref:
        problems.append(f"{where}: action {uses!r} is malformed")
        return
    if ref in MOVING_REFS:
        problems.append(f"{where}: action {uses!r} tracks moving ref {ref!r}; pin a tag or SHA")


def run_blocks(job):
    out = []
    steps = job.get("steps")
    if isinstance(steps, list):
        for i, step in enumerate(steps):
            if isinstance(step, dict) and isinstance(step.get("run"), str):
                out.append((i, step["run"]))
    return out


def referenced_paths(text):
    found = []
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        # Placeholder setup lines (mkdir -p / touch / [ -f ... ]) deliberately
        # create paths that need not exist in a clean checkout; checking those
        # tokens against the tree would reject the very step that prepares it.
        if "mkdir -p" in stripped or stripped.startswith("touch ") or "[ -f " in stripped:
            continue
        for raw in stripped.replace('"', " ").replace("'", " ").split():
            token = raw.rstrip(";,)").lstrip("(")
            if token.startswith("$") or token.startswith("-") or token.startswith("--"):
                continue
            # trim shell redirections and glob tail
            token = token.split(">>")[0].split(">")[0].split("<")[0]
            if not token:
                continue
            if not (token.startswith(REPO_ROOTS) or token in REPO_ROOTS):
                continue
            if any(ch in token for ch in "*?["):
                # glob: check the directory before the first wildcard
                head = re.split(r"[*?\[]", token)[0]
                if head.endswith("/"):
                    head = head[:-1]
                if head:
                    found.append(head)
                continue
            found.append(token)
    return found


def audit(root):
    """Return (problems, summary). Never raises for drift; raises Unreadable."""
    problems = []
    root = pathlib.Path(root).resolve()
    files = tracked_workflows(root)
    readme_path = root / README
    readme = readme_path.read_text(encoding="utf-8") if readme_path.is_file() else ""
    if not readme:
        problems.append(f"{README}: missing (every workflow must be documented)")

    names = {}
    workflow_files = []
    for path in files:
        rel = path.relative_to(root).as_posix()
        workflow_files.append(path.name)
        doc = load(path)
        name = doc.get("name")
        if not isinstance(name, str) or not name.strip():
            problems.append(f"{rel}: missing name")
        else:
            if name in names:
                problems.append(f"{rel}: duplicate workflow name {name!r} (also {names[name]})")
            names[name] = rel
        trig = normalize_triggers(triggers(doc))
        if not trig:
            problems.append(f"{rel}: missing on: trigger")
        jobs = doc.get("jobs")
        if not isinstance(jobs, dict) or not jobs:
            problems.append(f"{rel}: jobs must be a non-empty mapping")
            continue
        for job_id, job in jobs.items():
            where = f"{rel}:{job_id}"
            if not isinstance(job, dict):
                problems.append(f"{where}: job must be a mapping")
                continue
            if "runs-on" not in job and "uses" not in job:
                problems.append(f"{where}: job needs runs-on (or uses for a reusable workflow)")
            if "uses" in job:
                check_uses(job["uses"], problems, where)
            steps = job.get("steps")
            if "uses" not in job:
                if not isinstance(steps, list) or not steps:
                    problems.append(f"{where}: job has no steps")
                    continue
                for i, step in enumerate(steps):
                    sw = f"{where}:step[{i}]"
                    if not isinstance(step, dict):
                        problems.append(f"{sw}: step must be a mapping")
                        continue
                    has_uses = "uses" in step
                    has_run = isinstance(step.get("run"), str) and step["run"].strip()
                    if has_uses == has_run:
                        problems.append(f"{sw}: step needs exactly one of uses/run")
                        continue
                    if has_uses:
                        check_uses(step["uses"], problems, sw)
                        if step["uses"].startswith("./"):
                            local = root / step["uses"][2:].split("@")[0] / "action.yml"
                            if not local.exists() and not (root / step["uses"][2:].split("@")[0] / "action.yaml").exists():
                                problems.append(f"{sw}: local action {step['uses']!r} has no action.yml")
                    if has_run:
                        for token in referenced_paths(step["run"]):
                            target = root / token
                            if not target.exists():
                                problems.append(f"{sw}: references missing repo path {token!r}")
            # on: workflow_call reusable jobs may omit steps.

    # README coverage
    for fname in workflow_files:
        if fname not in readme:
            problems.append(f"{README}: workflow {fname} has no documentation row")
    referenced = set(re.findall(r"[A-Za-z0-9_.-]+\.ya?ml", readme))
    for ref in sorted(referenced):
        if ref not in workflow_files:
            # Only complain when the README line looks like a workflow table row.
            for line in readme.splitlines():
                if ref in line and line.strip().startswith("|") and ("workflows/" in line or ref in line):
                    problems.append(f"{README}: names {ref} but .github/workflows has no such file")
                    break

    summary = {
        "root": str(root),
        "workflows": workflow_files,
        "workflow_count": len(files),
        "job_count": sum(
            len(load(f).get("jobs") or {}) for f in files
        ),
        "problems": len(problems),
    }
    return problems, summary


def main(argv):
    as_json = "--json" in argv
    args = [a for a in argv[1:] if a != "--json"]
    root = pathlib.Path(args[0]).resolve() if args else pathlib.Path(__file__).resolve().parent.parent
    try:
        problems, summary = audit(root)
    except Unreadable as exc:
        sys.stderr.write(f"workflow-audit: {exc}\n")
        return 2
    if as_json:
        print(json.dumps({"summary": summary, "problems": problems}, ensure_ascii=False, indent=2))
    else:
        print(
            "workflows: %d file(s), %d job(s), %d problem(s)"
            % (summary["workflow_count"], summary["job_count"], summary["problems"])
        )
        for p in problems:
            print("  - " + p)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
