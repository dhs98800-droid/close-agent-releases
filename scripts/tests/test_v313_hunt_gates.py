#!/usr/bin/env python3
"""v3.1.1 regressions: the static gates must not silently scan zero files.

`git -C <dir> ls-files` exits 0 with EMPTY output when <dir> is not the top of
a git work tree and is not tracked by the enclosing repository (an extracted
source package inside a CI workspace, a fresh dist/ directory, any untracked
subdirectory). The gates treated that as "git tracks no files here", printed
0 findings and exited 0. They must audit such a directory by walking it.

Run: python3 scripts/tests/test_v313_hunt_gates.py -v
"""
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"


def run_script(name, *args):
    proc = subprocess.run(
        [sys.executable, str(SCRIPTS / name), *[str(a) for a in args]],
        capture_output=True,
        text=True,
        cwd=str(ROOT),
    )
    return proc.returncode, (proc.stdout + proc.stderr)


def load_script(name):
    path = SCRIPTS / name
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class UntrackedSubdirectoryIsStillAudited(unittest.TestCase):
    def setUp(self):
        self.probe = ROOT / f"v313-gate-probe-{os.getpid()}"
        shutil.rmtree(self.probe, True)
        self.addCleanup(shutil.rmtree, self.probe, True)
        self.probe.mkdir()

    def test_platform_audit_finds_unguarded_code_in_a_subdirectory(self):
        (self.probe / "probe.rs").write_text(
            "use std::os::unix::fs::PermissionsExt;\n", encoding="utf-8"
        )
        code, out = run_script("platform-audit.py", self.probe)
        self.assertNotEqual(
            code, 0,
            f"platform-audit silently passed an untracked subdirectory:\n{out}",
        )
        self.assertIn("1", out, f"the unguarded hit must be counted:\n{out}")

    def test_brand_check_finds_a_violation_in_a_subdirectory(self):
        (self.probe / "probe.js").write_text(
            "var m = 'claude-9-opus-not-on-the-allowlist';\n", encoding="utf-8"
        )
        code, out = run_script("brand-check.py", "--root", self.probe)
        self.assertNotEqual(
            code, 0,
            f"brand-check silently passed an untracked subdirectory:\n{out}",
        )
        self.assertIn("claude-9-opus-not-on-the-allowlist", out, out)

    def test_git_listing_is_refused_when_root_is_not_the_repo_toplevel(self):
        for name in ("platform-audit.py", "brand-check.py", "map-check.py", "doc-claims.py"):
            mod = load_script(name)
            self.assertTrue(
                hasattr(mod, "git_listing_if_repo_root"),
                f"{name} must decide whether git may be trusted for this root",
            )
            self.assertIsNone(
                mod.git_listing_if_repo_root(self.probe),
                f"{name}: an untracked subdirectory is not the repository root",
            )


class TrackedButDeletedFileDoesNotCrashTheAudit(unittest.TestCase):
    def test_platform_audit_skips_a_tracked_file_deleted_from_the_worktree(self):
        tmp = Path(tempfile.mkdtemp(prefix="v313-deleted-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        good = tmp / "a.rs"
        good.write_text("pub fn fine() {}\n", encoding="utf-8")
        env = dict(os.environ)
        subprocess.run(["git", "-C", str(tmp), "init", "-q"], check=True, env=env)
        subprocess.run(["git", "-C", str(tmp), "add", "a.rs"], check=True, env=env)
        subprocess.run(
            ["git", "-C", str(tmp), "-c", "user.name=t", "-c", "user.email=t@example.com",
             "commit", "-q", "-m", "seed"],
            check=True, env=env,
        )
        good.unlink()  # tracked in the index, gone from the working tree
        code, out = run_script("platform-audit.py", tmp)
        self.assertNotIn("Traceback", out, f"the gate crashed on a deleted file:\n{out}")
        self.assertEqual(code, 0, f"nothing unguarded remains in this tree:\n{out}")


if __name__ == "__main__":
    unittest.main(verbosity=2)
