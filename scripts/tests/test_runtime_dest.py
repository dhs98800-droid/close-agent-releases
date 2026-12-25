#!/usr/bin/env python3
"""Unit tests for scripts/validate-runtime-dest.sh (no compiler, no network).

BLD-001: build.sh used to run `rm -rf "$RES/$dest"` with `dest` taken straight
from build/runtime-manifest.toml. `dest = "."` deleted every tracked file under
close-app/resources/ (the source package ships seven READMEs there) and
`dest = "../.."` deleted files outside the repository. A guard nobody has seen
refuse a bad value is not a guard, so every case below feeds the real script a
real value and asserts the verdict.

The tree is never touched: every case runs inside a throwaway temp directory.

Run:  python3 scripts/tests/test_runtime_dest.py -v
Exit: 0 when every case behaves, 1 otherwise.
"""
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "validate-runtime-dest.sh"
BUILD_SH = ROOT / "build.sh"


def resolve(dest, root):
    """(exit code, stdout, stderr) from the real resolver."""
    p = subprocess.run(
        ["bash", str(SCRIPT), dest, str(root)],
        capture_output=True,
        text=True,
    )
    return p.returncode, p.stdout.strip(), p.stderr.strip()


class DestResolver(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="runtime-dest-"))
        self.res = self.tmp / "resources"
        self.res.mkdir()
        (self.res / "keep.txt").write_text("tracked\n", encoding="utf-8")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    # -- values that must be accepted --------------------------------------
    def test_plain_and_nested_names_are_accepted(self):
        for dest in ["python", "cli", "tokenizers/deepseek", "a-b_c.d"]:
            code, out, err = resolve(dest, self.res)
            self.assertEqual(code, 0, f"{dest!r} was refused: {err}")
            self.assertEqual(Path(out), (self.res / dest).resolve())

    def test_an_existing_directory_resolves_through_its_real_path(self):
        (self.res / "python").mkdir()
        code, out, _ = resolve("python", self.res)
        self.assertEqual(code, 0)
        self.assertEqual(Path(out), (self.res / "python").resolve())

    # -- values that must be refused ---------------------------------------
    def test_the_four_escape_shapes_are_refused(self):
        cases = {
            "": "empty",
            ".": "root itself",
            "..": "parent",
            "../x": "parent",
            "a/../../b": "parent",
            "/etc/passwd": "absolute",
            "C:/x": "drive",
            "a\\b": "backslash",
            "a//b": "empty component",
        }
        for dest, why in cases.items():
            code, out, err = resolve(dest, self.res)
            self.assertEqual(code, 1, f"{dest!r} ({why}) must be refused, got {code}")
            self.assertEqual(out, "", f"{dest!r} printed a path on refusal: {out!r}")
            self.assertTrue(err, f"{dest!r} was refused without a reason")

    def test_a_refusal_deletes_and_creates_nothing(self):
        before = sorted(p.name for p in self.res.iterdir())
        for dest in ["", ".", "..", "../..", "/tmp/x"]:
            resolve(dest, self.res)
        after = sorted(p.name for p in self.res.iterdir())
        self.assertEqual(before, after, "a refused dest changed the resources root")

    def test_a_symlinked_component_that_escapes_is_refused(self):
        outside = self.tmp / "outside"
        outside.mkdir()
        (outside / "staged.txt").write_text("not ours\n", encoding="utf-8")
        (self.res / "python").symlink_to(outside)
        code, out, err = resolve("python", self.res)
        self.assertEqual(code, 1, "a symlink out of the resources root must be refused")
        self.assertIn("outside the resources root", err)

    def test_a_symlink_that_stays_inside_is_accepted(self):
        (self.res / "real").mkdir()
        (self.res / "link").symlink_to(self.res / "real")
        code, out, err = resolve("link", self.res)
        self.assertEqual(code, 0, err)
        self.assertEqual(Path(out), (self.res / "real").resolve())

    # -- the build must actually call it -----------------------------------
    def test_build_sh_resolves_the_dest_before_it_deletes_anything(self):
        """A validator nobody calls protects nothing (BLD-001's actual shape)."""
        body = BUILD_SH.read_text(encoding="utf-8")
        start = body.index("stage_one() {")
        block = body[start:start + 1400]
        call = block.index("validate-runtime-dest.sh")
        delete = block.index('rm -rf "$out"')
        self.assertLess(call, delete, "stage_one deletes before it validates")
        self.assertNotIn('out="$RES/$dest"', block,
                         "stage_one still builds the deletion target by concatenation")

    def test_build_ps1_validates_the_dest_before_it_deletes_anything(self):
        body = (ROOT / "build.ps1").read_text(encoding="utf-8")
        start = body.index("function Stage-One {")
        block = body[start:start + 1400]
        call = block.index("Resolve-SafeDest")
        delete = block.index("Remove-Item -LiteralPath $out -Recurse -Force")
        self.assertLess(call, delete, "Stage-One deletes before it validates")
        self.assertNotIn("Join-Path $Res ($Dest", block,
                         "Stage-One still builds the deletion target by concatenation")


if __name__ == "__main__":
    unittest.main(verbosity=2)
