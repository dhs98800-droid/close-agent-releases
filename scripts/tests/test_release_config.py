import json
import subprocess
import sys
import tempfile
import shutil
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"


def run(cmd):
    return subprocess.run(cmd, capture_output=True, text=True)


class ReleaseConfigTests(unittest.TestCase):
    def test_release_config_is_consistent(self):
        r = run([sys.executable, str(SCRIPTS / "check-release-config.py"), str(ROOT)])
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("dhs98800-droid/close-agent-releases", r.stdout)

    def test_macos_update_zip_is_the_only_published_update_asset(self):
        tmp = Path(tempfile.mkdtemp(prefix="v440-manifest-"))
        try:
            dist = tmp / "dist"
            dist.mkdir()
            v = "4.4.0"
            (dist / f"Close-Agent-{v}-macos-aarch64.zip").write_bytes(b"app-bundle")
            (dist / f"Close-Agent-{v}-macos-aarch64.dmg").write_bytes(b"dmg")
            (dist / f"Close-Agent-{v}-windows-x64-setup.exe").write_bytes(b"exe")
            r = run([
                sys.executable, str(SCRIPTS / "release-manifest.py"),
                "--dist", str(dist), "--version", v,
                "--repo", "dhs98800-droid/close-agent-releases",
                "--published-at", "2026-12-25T00:00:00Z",
            ])
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("skipped (manual download only, not an update unit)", r.stdout)
            doc = json.loads((dist / "latest.json").read_text(encoding="utf-8"))
            self.assertEqual(set(doc["platforms"]), {"macos-aarch64"})
            self.assertEqual(
                doc["platforms"]["macos-aarch64"]["url"],
                f"https://github.com/dhs98800-droid/close-agent-releases/releases/download/v{v}/Close-Agent-{v}-macos-aarch64.zip",
            )
            self.assertEqual(doc["platforms"]["macos-aarch64"]["kind"], "app-bundle-zip")
            self.assertNotIn("windows-x86_64", doc["platforms"])
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    def test_dmg_and_exe_alone_do_not_produce_a_manifest(self):
        tmp = Path(tempfile.mkdtemp(prefix="v440-manual-only-"))
        try:
            dist = tmp / "dist"
            dist.mkdir()
            (dist / "Close-Agent-4.4.0-macos-aarch64.dmg").write_bytes(b"dmg")
            (dist / "Close-Agent-4.4.0-windows-x64-setup.exe").write_bytes(b"exe")
            r = run([
                sys.executable, str(SCRIPTS / "release-manifest.py"),
                "--dist", str(dist), "--version", "4.4.0",
                "--repo", "dhs98800-droid/close-agent-releases",
            ])
            self.assertNotEqual(r.returncode, 0,
                                "manual installers must not silently become an update unit")
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    def test_release_workflow_points_at_the_same_repository_and_changelog(self):
        wf = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
        self.assertIn("--repo dhs98800-droid/close-agent-releases", wf)
        self.assertNotIn("close-agent/close-agent", wf)
        self.assertIn("docs/CHANGELOG-$V.md", wf)
        self.assertIn("scripts/check-release-config.py", wf)


if __name__ == "__main__":
    unittest.main()
