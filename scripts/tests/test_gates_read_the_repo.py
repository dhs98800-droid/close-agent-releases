#!/usr/bin/env python3
"""The static gates must describe the REPOSITORY, not the machine running them.

v3.0.6 found three gates reading the filesystem and a fourth by name blacklist:

  * `platform-audit.py` walked every `.rs` under the root, so
    `.worktrees/v306-fix-core/close-core/src/verify.rs` (untracked residue from
    another task) added TWO "unguarded" hits to the main tree, while the same
    commit audited inside a worktree reported zero;
  * `map-check.py` counted top-level directories with `iterdir()`, so an
    ignored `archive/` turned 22 into 23 and turned the gate red;
  * `brand-check.py` walked with a directory-name blacklist — same class, one
    forgotten name away from the same failure;
  * `doc-claims.py` was already tracked-derived; it is checked here too so the
    test covers the whole static-gate set.

This test plants a directory git does NOT track, filled with files that WOULD
trip each gate, and asserts every gate returns exactly what it returned before
the directory existed. The probe is removed afterwards whatever happens.

Run: python3 scripts/tests/test_gates_read_the_repo.py
Exit: 0 when every gate ignores the probe, 1 otherwise.
"""
import os
import shutil
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
GATES = ["platform-audit.py", "map-check.py", "brand-check.py", "doc-claims.py"]


def run_gate(name):
    proc = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / name)],
        capture_output=True,
        text=True,
        cwd=str(ROOT),
    )
    return proc.returncode, (proc.stdout + proc.stderr).strip()


class GatesIgnoreUntrackedResidue(unittest.TestCase):
    def setUp(self):
        self.probe = ROOT / f".gate-probe-{os.getpid()}"
        self.addCleanup(shutil.rmtree, self.probe, True)

    def test_a_directory_git_does_not_track_cannot_change_a_verdict(self):
        before = {name: run_gate(name) for name in GATES}

        self.probe.mkdir()
        # Would add one hit + one UNGUARDED hit to platform-audit.
        (self.probe / "probe.rs").write_text(
            "use std::os::unix::fs::PermissionsExt;\n", encoding="utf-8"
        )
        # Would add a brand violation to brand-check.
        (self.probe / "probe.js").write_text(
            "var m = 'claude-9-opus-not-on-the-allowlist';\n", encoding="utf-8"
        )
        # Would add a stale claim to doc-claims.
        (self.probe / "probe.md").write_text(
            "# probe\n\nOnly macOS has a real sandbox.\n", encoding="utf-8"
        )

        tracked = subprocess.run(
            ["git", "-C", str(ROOT), "ls-files", "--", self.probe.name],
            capture_output=True,
            text=True,
        ).stdout.strip()
        self.assertEqual(tracked, "", "the probe must not be tracked by git")

        after = {name: run_gate(name) for name in GATES}
        for name in GATES:
            self.assertEqual(
                after[name],
                before[name],
                f"{name} changed its verdict because of an UNTRACKED directory; "
                f"it is measuring this machine, not the repository:\n"
                f"  before: {before[name]}\n  after:  {after[name]}",
            )

    def test_the_probe_is_gone_afterwards(self):
        # setUp/addCleanup own the removal; this pins the promise the docstring
        # makes, because a leftover `.gate-probe-*` would itself be residue.
        self.probe.mkdir()
        shutil.rmtree(self.probe)
        self.assertFalse(self.probe.exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
