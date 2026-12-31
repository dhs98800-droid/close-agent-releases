#!/usr/bin/env python3
"""Self-tests for scripts/workflow-audit.py: the gate must refuse bad fixtures."""
import importlib.util
import pathlib
import shutil
import sys
import tempfile
import textwrap
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "workflow-audit.py"
spec = importlib.util.spec_from_file_location("workflow_audit", SCRIPT)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

GOOD = """name: ci
on:
  push:
    branches: [main]
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: run a repo script
        run: python3 scripts/hello.py
"""
README = "| workflow | what |\n|---|---|\n| workflows/ci.yml | test |\n"


class WorkflowAuditTests(unittest.TestCase):
    def setUp(self):
        self.root = pathlib.Path(tempfile.mkdtemp(prefix="wf-audit-"))
        self.addCleanup(shutil.rmtree, self.root, True)
        (self.root / ".github" / "workflows").mkdir(parents=True)
        (self.root / "docs").mkdir(parents=True)
        (self.root / "scripts").mkdir()
        (self.root / "scripts" / "hello.py").write_text("print('hi')\n")
        (self.root / "docs" / "CI.md").write_text(README)

    def write(self, name, text):
        (self.root / ".github" / "workflows" / name).write_text(textwrap.dedent(text))

    def test_good_workflow_passes(self):
        self.write("ci.yml", GOOD)
        problems, summary = mod.audit(self.root)
        self.assertEqual(problems, [])
        self.assertEqual(summary["workflow_count"], 1)
        self.assertEqual(summary["job_count"], 1)

    def test_missing_runs_on_is_refused(self):
        self.write("ci.yml", GOOD.replace("    runs-on: ubuntu-latest\n", ""))
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("runs-on" in p for p in problems), problems)

    def test_unpinned_and_branch_actions_are_refused(self):
        self.write("ci.yml", GOOD.replace("actions/checkout@v4", "actions/checkout"))
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("@ref" in p for p in problems), problems)
        self.write("ci.yml", GOOD.replace("actions/checkout@v4", "actions/checkout@main"))
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("moving ref" in p for p in problems), problems)

    def test_missing_repo_path_is_refused(self):
        self.write("ci.yml", GOOD.replace("scripts/hello.py", "scripts/missing.py"))
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("missing repo path" in p for p in problems), problems)

    def test_undocumented_workflow_is_refused(self):
        self.write("ci.yml", GOOD)
        (self.root / "docs" / "CI.md").write_text("nothing here\n")
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("no documentation row" in p for p in problems), problems)

    def test_readme_naming_a_ghost_workflow_is_refused(self):
        self.write("ci.yml", GOOD)
        (self.root / "docs" / "CI.md").write_text(README + "| workflows/ghost.yml | gone |\n")
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("ghost.yml" in p for p in problems), problems)

    def test_invalid_yaml_is_unreadable(self):
        self.write("ci.yml", "name: ci\non: [\njobs: {}\n")
        with self.assertRaises(mod.Unreadable):
            mod.audit(self.root)

    def test_job_needs_steps(self):
        self.write("ci.yml", "name: ci\non: push\njobs:\n  empty:\n    runs-on: ubuntu-latest\n")
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("no steps" in p for p in problems), problems)


if __name__ == "__main__":
    unittest.main(verbosity=2)
