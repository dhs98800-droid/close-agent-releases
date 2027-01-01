#!/usr/bin/env python3
"""v3.12 P2 regression tests for scripts/, build.sh and build.ps1.

Run:  python3 scripts/tests/test_v312_p2.py -v
Exit: 0 when every case passes, 1 otherwise.

Every test here fails on the un-fixed baseline (8867bb9) and passes after the
P2 fixes; nothing touches the real repository tree (all mutations happen in
throwaway temp directories or local loopback servers).
"""
import hashlib
import http.server
import importlib.util
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"


def run(cmd, cwd=None, env=None, timeout=60):
    return subprocess.run(
        cmd,
        cwd=str(cwd or ROOT),
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )


# ===========================================================================
# build.sh / build.ps1 / package-source.sh / launcher / dmg helpers
# ===========================================================================
class BuildScriptTests(unittest.TestCase):
    def test_build_sh_has_no_dead_toml_str(self):
        body = (ROOT / "build.sh").read_text(encoding="utf-8")
        self.assertNotIn("toml_str", body, "dead toml_str helper is still defined")

    def test_build_sh_app_only_is_not_a_dead_flag(self):
        r = run(["bash", "build.sh", "--app-only", "--with-dmg"], timeout=30)
        out = r.stdout + r.stderr
        self.assertNotEqual(r.returncode, 0, f"contradictory flags accepted: {out}")
        self.assertIn("conflict", out.lower(),
                      "--app-only + --with-dmg must be rejected explicitly")
        self.assertIn("--app-only", out)

    def test_build_sh_target_requires_a_value(self):
        r = run(["bash", "build.sh", "--target"], timeout=30)
        out = r.stdout + r.stderr
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("--target", out)
        self.assertRegex(out, r"(needs|requires) a value")

    def test_value_flags_require_a_value(self):
        cases = [
            (["bash", "scripts/build-linux-packages.sh", "--triple"], "--triple"),
            (["bash", "scripts/build-linux-packages.sh", "--dist"], "--dist"),
            (["bash", "scripts/build-linux-packages.sh", "--require"], "--require"),
            (["bash", "scripts/fetch-runtime-resources.sh", "--target"], "--target"),
            (["bash", "scripts/fetch-runtime-resources.sh", "--from-dir"], "--from-dir"),
        ]
        for cmd, flag in cases:
            with self.subTest(flag=flag, script=cmd[1]):
                r = run(cmd, timeout=30)
                out = r.stdout + r.stderr
                self.assertNotEqual(r.returncode, 0)
                self.assertIn(flag, out, f"silent exit: no message naming {flag}")
                self.assertRegex(out, r"(needs|requires) a value")

    def test_build_ps1_generates_build_info_with_the_same_shape_as_build_sh(self):
        ps = (ROOT / "build.ps1").read_text(encoding="utf-8")
        self.assertIn("build-info.json", ps)
        for key in ["version", "git_hash", "git_dirty", "built_at", "built_by", "target"]:
            self.assertRegex(ps, rf"(?m)^\s*{key}\s*=",
                             f"build.ps1 build-info is missing key {key}")
        for value in ["$Version", "$GitHash", "$GitDirty", "$BuiltAt", "build.ps1", "$Triple"]:
            self.assertIn(value, ps)
        block = ps[ps.index("$BuildInfo = [ordered]@"):ps.index("$BuildInfoPath")]
        self.assertIn('built_by  = "build.ps1"', block)
        self.assertIn("target    = $Triple", block)
        info_at = ps.index("build-info.json")
        tauri_at = ps.index("cargo tauri build")
        self.assertLess(info_at, tauri_at,
                        "build-info.json must be written before cargo tauri build")
        self.assertIn("WriteAllText", ps, "write UTF-8 without a BOM (PS 5.1 would add one)")
        self.assertIn("UTF8Encoding($false)", ps)

    def test_build_ps1_remaps_rust_paths_like_build_sh(self):
        ps = (ROOT / "build.ps1").read_text(encoding="utf-8")
        self.assertIn("--remap-path-prefix", ps)
        self.assertIn("=/cargo", ps)
        self.assertIn("=/close-agent-src", ps)
        self.assertIn("$env:RUSTFLAGS", ps)
        self.assertIn("CARGO_HOME", ps)
        self.assertIn("Get-Location", ps)
        remap_at = ps.index("--remap-path-prefix")
        compile_at = ps.index("cargo build --release --locked -p close-cli")
        self.assertLess(remap_at, compile_at,
                        "RUSTFLAGS remap must be set before the first cargo build")
        self.assertNotIn("/" + "Users/", ps, "build.ps1 must not hardcode a personal path")

    def test_package_source_has_no_self_contradicting_review_include(self):
        body = (SCRIPTS / "package-source.sh").read_text(encoding="utf-8")
        self.assertNotIn("--include 'REVIEW-PROMPT", body,
                         "an include for a banned review prompt is dead/contradictory")
        self.assertNotRegex(body, r"--include\s+['\"]?[^'\"\n]*REVIEW-PROMPT")
        self.assertIn("NEUTRAL_BANNED", body)
        self.assertIn("REVIEW-PROMPT", body)

    def test_close_window_ignored_test_has_manual_entry(self):
        wrapper = SCRIPTS / "verify-close-window.sh"
        self.assertTrue(wrapper.is_file(), "missing manual entry point for the ignored test")
        text = wrapper.read_text(encoding="utf-8")
        self.assertIn("--ignored", text)
        self.assertIn("-p close-app --test v3_close_window", text)
        test_src = (ROOT / "close-app" / "tests" / "v3_close_window.rs").read_text(encoding="utf-8")
        self.assertEqual(len(re.findall(r"(?m)^#\[ignore", test_src)), 1,
                         "the real-window test must keep exactly one documented #[ignore]")
        self.assertIn("scripts/verify-close-window.sh", test_src)


# ===========================================================================
# release-manifest.py
# ===========================================================================
class ReleaseManifestTests(unittest.TestCase):
    SCRIPT = SCRIPTS / "release-manifest.py"

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="v312-manifest-"))
        self.dist = self.tmp / "dist"
        self.dist.mkdir()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def put(self, name, data=b"x"):
        (self.dist / name).write_bytes(data)

    def invoke(self, *extra, env=None):
        full_env = dict(os.environ)
        full_env.pop("SOURCE_DATE_EPOCH", None)
        if env:
            full_env.update(env)
        return run(
            [sys.executable, str(self.SCRIPT), "--dist", str(self.dist),
             "--version", "3.0.10", "--repo", "acme/close-agent",
             "--base-url", "https://example.invalid/releases", *extra],
            env=full_env,
        )

    def manifest(self):
        return json.loads((self.dist / "latest.json").read_text(encoding="utf-8"))

    def test_published_at_is_deterministic_not_wall_clock(self):
        self.put("Close-Agent-3.0.10-macos-aarch64.zip")
        r1 = self.invoke()
        self.assertEqual(r1.returncode, 0, r1.stderr)
        first = (self.dist / "latest.json").read_bytes()
        self.assertEqual(self.manifest()["published_at"], "",
                         "default output must not embed the wall clock")
        r2 = self.invoke()
        self.assertEqual(r2.returncode, 0, r2.stderr)
        self.assertEqual(first, (self.dist / "latest.json").read_bytes(),
                         "two identical runs must produce identical bytes")

    def test_published_at_explicit_flag_and_source_date_epoch(self):
        self.put("Close-Agent-3.0.10-macos-aarch64.zip")
        r = self.invoke("--published-at", "2026-12-13T00:00:00Z")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.manifest()["published_at"], "2026-12-13T00:00:00Z")
        r = self.invoke(env={"SOURCE_DATE_EPOCH": "1700000000"})
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.manifest()["published_at"], "2023-11-14T22:13:20Z")
        r = self.invoke("--published-at", "not-a-time")
        self.assertNotEqual(r.returncode, 0)

    def test_only_assets_matching_the_requested_version_are_included(self):
        self.put("Close-Agent-3.0.10-macos-aarch64.zip", b"new-mac")
        self.put("Close-Agent-3.0.9-macos-aarch64.zip", b"old-mac")
        self.put("Close-Agent-3.0.9-windows-x64.zip", b"old-win")
        r = self.invoke()
        self.assertEqual(r.returncode, 0, r.stderr)
        doc = self.manifest()
        self.assertEqual(sorted(doc["platforms"]), ["macos-aarch64"],
                         "stale 3.0.9 windows asset must not be published under 3.0.10")
        self.assertIn("3.0.10-macos-aarch64.zip", doc["platforms"]["macos-aarch64"]["url"])

    def test_only_stale_assets_is_an_error(self):
        self.put("Close-Agent-3.0.9-macos-aarch64.zip", b"old-mac")
        r = self.invoke()
        self.assertNotEqual(r.returncode, 0, "old-version assets must not yield a manifest")
        self.assertFalse((self.dist / "latest.json").exists())


# ===========================================================================
# verify-source-package.py
# ===========================================================================
class VerifySourcePackageTests(unittest.TestCase):
    SCRIPT = SCRIPTS / "verify-source-package.py"

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="v312-srcpkg-"))

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def make_zip(self, extra=None):
        import zipfile
        root = "Close-Agent-Source-test"
        files = {
            f"{root}/AI-ENTRY.md": b"# entry\n",
            f"{root}/build/runtime-manifest.toml": (
                b'[[runtime]]\nname = "python"\ntarget = "*"\n'
                b'source = "FILL-ME"\nsha256 = ""\nrequired = true\n'
            ),
            f"{root}/build/neutral-allowlist.txt": b"# empty\n",
        }
        files.update(extra or {})
        path = self.tmp / f"pkg-{len(list(self.tmp.iterdir()))}.zip"
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as zf:
            for name, data in sorted(files.items()):
                zf.writestr(name, data)
        return path

    def verify(self, path):
        return run([sys.executable, str(self.SCRIPT), str(path)], timeout=60)

    def test_clean_minimal_archive_passes(self):
        r = self.verify(self.make_zip())
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_new_forbidden_suffixes_are_rejected(self):
        suffixes = [".so", ".dylib", ".a", ".o", ".tar", ".gz", ".tgz", ".msi", ".app"]
        for suffix in suffixes:
            with self.subTest(suffix=suffix):
                z = self.make_zip({
                    "Close-Agent-Source-test/extra/payload" + suffix: b"not a real binary",
                })
                r = self.verify(z)
                self.assertNotEqual(r.returncode, 0,
                                    f"{suffix} payload should be rejected by suffix")
                self.assertIn("forbidden binary/log artifact", r.stderr)

    def test_small_pe_without_forbidden_suffix_is_rejected(self):
        pe = b"MZ" + b"\x00" * 126  # 128 bytes, below the old >4096 threshold
        r = self.verify(self.make_zip({"Close-Agent-Source-test/tool": pe}))
        self.assertNotEqual(r.returncode, 0, "a small PE must be caught by the magic check")
        self.assertIn("executable image", r.stderr)
        self.assertIn("PE", r.stderr)

    def test_mz_below_dos_header_is_not_treated_as_pe(self):
        tiny = b"MZ" + b"short text"  # 12 bytes: cannot hold a DOS header
        r = self.verify(self.make_zip({"Close-Agent-Source-test/notes.txt": tiny}))
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_zero_byte_cli_placeholders_stay_allowed(self):
        r = self.verify(self.make_zip({
            "Close-Agent-Source-test/close-app/resources/cli/close.exe": b"",
        }))
        self.assertEqual(r.returncode, 0, r.stderr)


# ===========================================================================
# verify-macos-universal.py
# ===========================================================================
class UniversalVerifierTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        spec = importlib.util.spec_from_file_location(
            "verify_macos_universal_v312", SCRIPTS / "verify-macos-universal.py")
        cls.mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.mod)

    def test_non_macho_files_never_spawn_lipo(self):
        with tempfile.TemporaryDirectory() as tmp:
            text = Path(tmp) / "README.txt"
            text.write_text("plain text resource", encoding="utf-8")
            data = Path(tmp) / "vocab.json"
            data.write_text("{}", encoding="utf-8")
            macho = Path(tmp) / "close-app"
            macho.write_bytes(b"\xcf\xfa\xed\xfe" + b"\x00" * 64)
            calls = []

            class Result:
                returncode = 0
                stdout = "arm64 x86_64\n"

            def fake_run(cmd, **kwargs):
                calls.append(cmd)
                return Result()

            with mock.patch.object(self.mod.subprocess, "run", side_effect=fake_run):
                self.assertIsNone(self.mod.architectures(str(text)))
                self.assertIsNone(self.mod.architectures(str(data)))
                self.assertEqual(calls, [], "lipo was invoked for non-Mach-O resources")
                archs = self.mod.architectures(str(macho))
            self.assertEqual(archs, {"arm64", "x86_64"})
            self.assertEqual(len(calls), 1)
            self.assertEqual(calls[0][0], "lipo")
            self.assertEqual(calls[0][2], str(macho))


# ===========================================================================
# scripts/close-launcher.sh
# ===========================================================================
class CloseLauncherTests(unittest.TestCase):
    LAUNCHER = SCRIPTS / "close-launcher.sh"

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="v312-launcher-"))
        self.app = self.tmp / 'Close "Agent" Chinese.app'
        cli = self.app / "Contents" / "Resources" / "close-cli" / "close"
        cli.parent.mkdir(parents=True)
        cli.write_text('#!/bin/sh\nprintf "ARGS:%s\\n" "$*"\nexit 0\n', encoding="utf-8")
        cli.chmod(0o755)
        cfg = self.tmp / "xdg" / "close"
        cfg.mkdir(parents=True)
        (cfg / "launcher.json").write_text(
            json.dumps({"app": str(self.app)}, ensure_ascii=False), encoding="utf-8")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def invoke(self, path_value=None):
        env = dict(os.environ)
        env.pop("CLOSE_APP_PATH", None)
        env["HOME"] = str(self.tmp / "home")
        env["XDG_CONFIG_HOME"] = str(self.tmp / "xdg")
        if path_value is not None:
            env["PATH"] = path_value
        return run(["/bin/sh", str(self.LAUNCHER), "hello", "world"], env=env, timeout=20)

    def test_escaped_quote_and_non_ascii_path_resolve(self):
        r = self.invoke()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.strip(), "ARGS:hello world")

    def test_python3_absent_falls_back_to_posix_awk(self):
        awk = shutil.which("awk")
        self.assertIsNotNone(awk)
        bin_dir = self.tmp / "bin"
        bin_dir.mkdir()
        os.symlink(awk, bin_dir / "awk")
        r = self.invoke(path_value=str(bin_dir))
        self.assertEqual(r.returncode, 0,
                         f"awk fallback failed: {r.stderr}")
        self.assertEqual(r.stdout.strip(), "ARGS:hello world")


# ===========================================================================
# scripts/fetch-runtime-resources.sh
# ===========================================================================
class _ServerState:
    def __init__(self, payload):
        self.payload = payload
        self.truncate = False
        self.requests = 0


class _Server:
    def __init__(self, payload):
        self.state = _ServerState(payload)
        state = self.state

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                state.requests += 1
                data = state.payload
                self.send_response(200)
                self.send_header("Content-Type", "application/gzip")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                if state.truncate:
                    self.wfile.write(data[: max(1, len(data) // 3)])
                    self.wfile.flush()
                    self.close_connection = True
                    return
                self.wfile.write(data)
                self.wfile.flush()

            def log_message(self, *args):
                pass

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.httpd.shutdown()
        self.httpd.server_close()

    @property
    def port(self):
        return self.httpd.server_address[1]


def _tar_gz_bytes():
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        data = b"hello-from-runtime"
        info = tarfile.TarInfo("top/data.txt")
        info.size = len(data)
        tf.addfile(info, io.BytesIO(data))
    return buf.getvalue()


class FetchRuntimeResourcesTests(unittest.TestCase):
    FETCH = SCRIPTS / "fetch-runtime-resources.sh"
    VALIDATE = SCRIPTS / "validate-runtime-dest.sh"

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="v312-fetch-"))

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def make_repo(self, source, sha="", dest="my-python", required=True, lock=None):
        repo = self.tmp / "repo"
        (repo / "scripts").mkdir(parents=True)
        shutil.copy2(self.FETCH, repo / "scripts" / "fetch-runtime-resources.sh")
        shutil.copy2(self.VALIDATE, repo / "scripts" / "validate-runtime-dest.sh")
        (repo / "build").mkdir()
        (repo / "build" / "targets.toml").write_text(
            '[[target]]\nid = "linux-x86_64"\nruntime_dir = "linux-x86_64"\n',
            encoding="utf-8")
        req = "true" if required else "false"
        (repo / "build" / "runtime-manifest.toml").write_text(
            f'[[runtime]]\nname = "python"\ntarget = "linux-x86_64"\n'
            f'version = "3.12"\nsource = "{source}"\nsha256 = "{sha}"\n'
            f'required = {req}\ndest = "{dest}"\n',
            encoding="utf-8")
        if lock is not None:
            (repo / "build" / "runtime-lock").mkdir()
            (repo / "build" / "runtime-lock" / "linux-x86_64.json").write_text(
                json.dumps(lock), encoding="utf-8")
        (repo / "close-app" / "resources" / "platforms" / "linux-x86_64").mkdir(parents=True)
        return repo

    def lock(self, sha="", size=0, url="", dest="my-python", required=True):
        # size stays 0 unless a test needs it: verify_staged compares it with
        # the *staged directory* bytes, while the lock generated by
        # generate-runtime-lock.py records the archive size; these tests target
        # archive cache/verify behavior, not that pre-existing size convention.
        return {
            "schema": 1, "target": "linux-x86_64", "runtime_dir": "linux-x86_64",
            "resources": [{
                "name": "python", "version": "3.12", "kind": "auto", "url": url,
                "sha256": sha, "size": size, "arch": "", "dest": dest,
                "required": required, "bundled": False,
            }],
        }

    def fetch(self, repo, *args):
        return run(["bash", str(repo / "scripts" / "fetch-runtime-resources.sh"), *args],
                   cwd=repo, timeout=60)

    def test_from_dir_uses_dest_and_replaces_stale_files(self):
        repo = self.make_repo("FILL-ME", dest="my-python", required=False,
                              lock=self.lock(dest="my-python", required=False))
        platform = repo / "close-app" / "resources" / "platforms" / "linux-x86_64"
        (platform / "my-python").mkdir()
        (platform / "my-python" / "stale.txt").write_text("old", encoding="utf-8")
        src = self.tmp / "src"
        src.mkdir()
        (src / "fresh.txt").write_text("new", encoding="utf-8")
        r = self.fetch(repo, "--target", "linux-x86_64", "--from-dir", f"python={src}")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        dest = platform / "my-python"
        self.assertTrue((dest / "fresh.txt").is_file(), "payload must land in dest, not name")
        self.assertFalse((dest / "stale.txt").exists(),
                         "--from-dir must clear the destination subdirectory first")
        self.assertFalse((platform / "python").exists(),
                         "dest != name must not stage under name")

    def test_integrity_check_runs_after_staging(self):
        repo = self.make_repo("FILL-ME", dest="my-python", required=False,
                              lock=self.lock(dest="my-python", required=False))
        src = self.tmp / "bad-src"
        src.mkdir()
        fake = src / "fake-exec"
        fake.write_bytes(b"XXXX" * 1200)
        fake.chmod(0o755)
        r = self.fetch(repo, "--target", "linux-x86_64", "--from-dir", f"python={src}")
        out = r.stdout + r.stderr
        self.assertNotEqual(r.returncode, 0,
                            "newly staged non-ELF executable must fail the integrity check")
        self.assertIn("not a linux executable", out)

    def test_download_goes_through_part_and_unpacks_into_dest(self):
        data = _tar_gz_bytes()
        sha = hashlib.sha256(data).hexdigest()
        with _Server(data) as srv:
            repo = self.make_repo(
                f"url:http://127.0.0.1:{srv.port}/python.tar.gz", sha=sha,
                dest="my-python", lock=self.lock(sha=sha))
            r = self.fetch(repo, "--target", "linux-x86_64")
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        cache = repo / "build" / ".cache" / "python-linux-x86_64-python.tar.gz"
        self.assertTrue(cache.is_file())
        self.assertEqual(cache.read_bytes(), data)
        self.assertEqual(list(cache.parent.glob("*.part")), [])
        self.assertTrue(
            (repo / "close-app" / "resources" / "platforms" / "linux-x86_64"
             / "my-python" / "data.txt").is_file())

    def test_interrupted_download_leaves_no_cache_and_recovers(self):
        data = _tar_gz_bytes()
        sha = hashlib.sha256(data).hexdigest()
        with _Server(data) as srv:
            srv.state.truncate = True
            repo = self.make_repo(
                f"url:http://127.0.0.1:{srv.port}/python.tar.gz", sha=sha,
                lock=self.lock(sha=sha))
            r1 = self.fetch(repo, "--target", "linux-x86_64")
            cache = repo / "build" / ".cache" / "python-linux-x86_64-python.tar.gz"
            self.assertNotEqual(r1.returncode, 0)
            self.assertFalse(cache.exists(),
                             "a truncated download must not become the cached archive")
            self.assertEqual(list(cache.parent.glob("*.part")), [],
                             "the .part temp file must be removed on failure")
            srv.state.truncate = False
            r2 = self.fetch(repo, "--target", "linux-x86_64")
            self.assertEqual(r2.returncode, 0, r2.stdout + r2.stderr)
            self.assertTrue(cache.is_file())

    def test_corrupt_cache_is_replaced_by_a_fresh_download(self):
        data = _tar_gz_bytes()
        sha = hashlib.sha256(data).hexdigest()
        with _Server(data) as srv:
            repo = self.make_repo(
                f"url:http://127.0.0.1:{srv.port}/python.tar.gz", sha=sha,
                lock=self.lock(sha=sha))
            cache = repo / "build" / ".cache" / "python-linux-x86_64-python.tar.gz"
            cache.parent.mkdir(parents=True)
            cache.write_bytes(b"truncated garbage")
            cache.with_name(cache.name + ".part").write_bytes(b"stale partial")
            r = self.fetch(repo, "--target", "linux-x86_64")
            self.assertEqual(r.returncode, 0,
                             "corrupt cache must be re-downloaded, not trusted: "
                             + r.stdout + r.stderr)
            self.assertGreaterEqual(srv.state.requests, 1)
        self.assertEqual(cache.read_bytes(), data)
        self.assertFalse(cache.with_name(cache.name + ".part").exists())

    def test_non_strict_corrupt_download_is_rejected_before_unpack(self):
        bad = b"this is not a gzip archive at all"
        with _Server(bad) as srv:
            repo = self.make_repo(
                f"url:http://127.0.0.1:{srv.port}/python.tar.gz", sha="",
                lock=self.lock(sha="", size=0))
            r = self.fetch(repo, "--target", "linux-x86_64")
            out = r.stdout + r.stderr
            cache = repo / "build" / ".cache" / "python-linux-x86_64-python.tar.gz"
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("invalid or truncated", out)
            self.assertFalse(cache.exists(),
                             "a corrupt unpinned download must not stay in the cache")


# ===========================================================================
# scripts/build-macos-dmg.sh
# ===========================================================================
class BuildMacOsDmgTests(unittest.TestCase):
    SCRIPT = SCRIPTS / "build-macos-dmg.sh"

    def test_python_check_uses_arch_not_localized_error_text(self):
        body = self.SCRIPT.read_text(encoding="utf-8")
        self.assertNotIn("Bad CPU type", body)
        self.assertIn("arch_list_supports_host", body)
        self.assertIn('lipo -archs "$PY"', body)
        self.assertIn('uname -m', body)
        m = re.search(r"arch_list_supports_host\(\) \{.*?\n\}", body, re.S)
        self.assertIsNotNone(m, "missing arch_list_supports_host function")
        func = m.group(0)
        cases = [
            ("arm64 x86_64", "arm64", 0),
            ("arm64 x86_64", "x86_64", 0),
            ("x86_64", "arm64", 1),
            ("arm64", "x86_64", 1),
            ("aarch64", "arm64", 0),
            ("", "arm64", 0),
        ]
        for archs, host, expected in cases:
            with self.subTest(archs=archs, host=host):
                script = f'{func}\narch_list_supports_host "{archs}" "{host}"\n'
                r = run(["bash", "-c", script], timeout=10)
                self.assertEqual(r.returncode, expected, r.stderr)


# ===========================================================================
# scripts/check-pin.py — data-state consistency (no fabricated pins)
# ===========================================================================
class CheckPinDataStateTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        spec = importlib.util.spec_from_file_location("check_pin_v312", SCRIPTS / "check-pin.py")
        cls.mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.mod)

    def test_every_target_lock_agrees_with_manifest(self):
        manifest = ROOT / "build" / "runtime-manifest.toml"
        locks = sorted((ROOT / "build" / "runtime-lock").glob("*.json"))
        self.assertTrue(locks)
        for lock in locks:
            target = lock.stem
            with self.subTest(target=target):
                unpinned, problems, pinned = self.mod.check(
                    target, str(manifest), str(lock))
                self.assertEqual(problems, [],
                                 f"{target}: lock and manifest disagree: {problems}")
                self.assertTrue(pinned or unpinned)
        # macos-aarch64 is the reference target documented as pinned.
        unpinned, problems, pinned = self.mod.check(
            "macos-aarch64", str(manifest),
            str(ROOT / "build" / "runtime-lock" / "macos-aarch64.json"))
        self.assertEqual(problems, [])
        self.assertEqual(unpinned, [])
        self.assertIn("python", pinned)


if __name__ == "__main__":
    unittest.main(verbosity=2)
