#!/usr/bin/env python3
"""Cross-platform CLI build tooling: architecture checks and packaging.

Covers the pieces that turn a cross-compiled binary into a release artifact:
  * verify-binary-arch.py reads ELF/PE headers and rejects a wrong machine;
  * package-cli-release.sh builds deterministic tar.gz/.deb/.zip archives
    when SOURCE_DATE_EPOCH is set (same inputs, byte-identical outputs);
  * the .deb builder switch (CLOSE_DEB_BUILDER=python|dpkg) keeps the Python
    builder's layout deterministic while the dpkg-deb branch is accepted too;
  * the Linux install.sh / uninstall.sh lifecycle in a temporary prefix.

Synthetic header-only binaries keep the test fast and independent of any
real cross build; the real binaries are verified by the build pipeline.

Run: python3 scripts/tests/test_cross_packaging.py
"""
import gzip
import io
import lzma
import os
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
VERIFY = ROOT / "scripts" / "verify-binary-arch.py"
PACKAGE = ROOT / "scripts" / "package-cli-release.sh"
EPOCH = "1767225600"


def elf_header(machine, bits=2):
    head = bytearray(64)
    head[0:4] = b"\x7fELF"
    head[4] = bits
    head[5] = 1
    struct.pack_into("<H", head, 18, machine)
    return bytes(head)


def pe_header(machine):
    pe_off = 0x80
    head = bytearray(pe_off + 24)
    head[0:2] = b"MZ"
    struct.pack_into("<I", head, 0x3C, pe_off)
    head[pe_off:pe_off + 4] = b"PE\x00\x00"
    struct.pack_into("<H", head, pe_off + 4, machine)
    return bytes(head)


def run(cmd, env=None):
    full = os.environ.copy()
    if env:
        full.update(env)
    return subprocess.run(cmd, cwd=str(ROOT), env=full, capture_output=True, text=True)


def read_ar(raw):
    """Parse a Debian .deb ar archive into an ordered member dict."""
    assert raw.startswith(b"!<arch>\n"), raw[:8]
    members = {}
    pos = 8
    while pos + 60 <= len(raw):
        hdr = raw[pos:pos + 60]
        if hdr[58:60] != b"`\n":
            break
        name = hdr[:16].decode().strip().rstrip("/")
        size = int(hdr[48:58].decode().strip())
        data = raw[pos + 60:pos + 60 + size]
        members[name] = data
        pos += 60 + size + (size % 2)
    return members


def unpack_deb_tar(member_name, data):
    """Return the tar bytes of a control/data member (gzip, xz or zstd)."""
    if member_name.endswith(".tar.gz"):
        return gzip.decompress(data)
    if member_name.endswith(".tar.xz"):
        return lzma.decompress(data)
    if member_name.endswith(".tar.zst"):
        if shutil.which("zstd") is None:
            raise unittest.SkipTest("zstd binary is required to inspect .tar.zst")
        proc = subprocess.run(["zstd", "-dc"], input=data, capture_output=True)
        assert proc.returncode == 0, proc.stderr
        return proc.stdout
    raise AssertionError("unexpected deb tar member: %s" % member_name)


def find_deb_tar(members, prefix):
    """Find control.tar.* or data.tar.* regardless of compression suffix."""
    matches = [n for n in members if n.startswith(prefix + ".tar.")]
    assert len(matches) == 1, (prefix, list(members))
    return matches[0]


FAKE_DPKG_DEB = r'''#!/usr/bin/env python3
"""Minimal dpkg-deb stand-in: writes an ar .deb with xz tars like Ubuntu."""
import io
import lzma
import os
import sys
import tarfile

root, out = sys.argv[-2], sys.argv[-1]
log = os.environ.get("FAKE_DPKG_LOG")
if log:
    with open(log, "w") as fh:
        fh.write(os.environ.get("SOURCE_DATE_EPOCH", ""))


def tar_xz(entries):
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w") as tf:
        for arcname, path in entries:
            tf.add(path, arcname=arcname)
    return lzma.compress(raw.getvalue())


def member(name, data):
    header = ("%-16s%-12d%-6d%-6d%-8s%-10d`\n" % (
        name, 0, 0, 0, "100644", len(data))).encode("ascii")
    return header + data + (b"\n" if len(data) % 2 else b"")


control = tar_xz([("./control", os.path.join(root, "DEBIAN", "control"))])
data = tar_xz([("./opt/close-agent/close",
                os.path.join(root, "opt", "close-agent", "close"))])
blob = (b"!<arch>\n" + member("debian-binary", b"2.0\n")
        + member("control.tar.xz", control) + member("data.tar.xz", data))
with open(out, "wb") as fh:
    fh.write(blob)
'''


class VerifyBinaryArch(unittest.TestCase):
    def check(self, data, triple):
        with tempfile.NamedTemporaryFile(delete=False) as fh:
            fh.write(data)
            path = fh.name
        self.addCleanup(os.unlink, path)
        return run([sys.executable, str(VERIFY), path, triple])

    def test_accepts_matching_elf_and_pe(self):
        self.assertEqual(self.check(elf_header(0x3E), "x86_64-unknown-linux-gnu").returncode, 0)
        self.assertEqual(self.check(elf_header(0xB7), "aarch64-unknown-linux-gnu").returncode, 0)
        self.assertEqual(self.check(pe_header(0x8664), "x86_64-pc-windows-gnu").returncode, 0)

    def test_rejects_the_wrong_machine(self):
        r = self.check(elf_header(0x3E), "aarch64-unknown-linux-gnu")
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("does not match", r.stderr)
        r = self.check(elf_header(0xB7), "x86_64-pc-windows-gnu")
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_rejects_non_executables_and_32bit_elf(self):
        self.assertNotEqual(self.check(b"not a binary", "x86_64-unknown-linux-gnu").returncode, 0)
        self.assertNotEqual(
            self.check(elf_header(0x3E, bits=1), "x86_64-unknown-linux-gnu").returncode, 0
        )


class PackageRelease(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="close-pkg-test-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.inp = self.tmp / "in"
        self.inp.mkdir()
        (self.inp / f"Close-Agent-{self.version()}-linux-aarch64-cli").write_bytes(
            elf_header(0xB7) + b"x" * 128
        )
        (self.inp / f"Close-Agent-{self.version()}-linux-aarch64-mcp").write_bytes(
            elf_header(0xB7) + b"m" * 64
        )
        (self.inp / f"Close-Agent-{self.version()}-windows-x64-cli.exe").write_bytes(
            pe_header(0x8664) + b"w" * 128
        )

    @staticmethod
    def version():
        for line in (ROOT / "Cargo.toml").read_text(encoding="utf-8").splitlines():
            if line.startswith("version") and "=" in line:
                return line.split('"')[1]
        raise AssertionError("workspace version missing")

    def package(self, target, out, tz=None, builder="python", extra_env=None):
        # Pin the Python die builder by default so the archive layout checked
        # here does not depend on whether the host has dpkg-deb (Ubuntu CI).
        env = {"SOURCE_DATE_EPOCH": EPOCH, "CLOSE_DEB_BUILDER": builder}
        if tz:
            env["TZ"] = tz
        if extra_env:
            env.update(extra_env)
        r = run(
            ["bash", str(PACKAGE), target, "--from", str(self.inp), "--out", str(out)],
            env=env,
        )
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r

    def test_linux_packages_are_byte_reproducible(self):
        # Different host time zones must still yield identical archives.
        a, b = self.tmp / "a", self.tmp / "b"
        self.package("linux-aarch64", a, tz="UTC", builder="python")
        self.package("linux-aarch64", b, tz="Asia/Shanghai", builder="python")
        ver = self.version()
        for name in (f"Close-Agent-{ver}-linux-aarch64.tar.gz", f"Close-Agent-{ver}-linux-aarch64.deb"):
            self.assertEqual((a / name).read_bytes(), (b / name).read_bytes(), name)
        self.assertEqual(
            (a / "SHA256SUMS.txt").read_text().splitlines(),
            (b / "SHA256SUMS.txt").read_text().splitlines(),
        )

    def test_linux_archive_layout_and_metadata(self):
        out = self.tmp / "out"
        self.package("linux-aarch64", out)
        ver = self.version()
        tar_path = out / f"Close-Agent-{ver}-linux-aarch64.tar.gz"
        with tarfile.open(tar_path) as tf:
            names = tf.getnames()
            self.assertIn(f"close-agent-{ver}-linux-aarch64/close", names)
            self.assertIn(f"close-agent-{ver}-linux-aarch64/install.sh", names)
            for m in tf.getmembers():
                self.assertEqual(m.mtime, int(EPOCH), m.name)
                self.assertFalse(m.name.startswith("/"))
            install = tf.getmember(f"close-agent-{ver}-linux-aarch64/install.sh")
            self.assertTrue(install.mode & 0o111)
            close = tf.getmember(f"close-agent-{ver}-linux-aarch64/close")
            self.assertTrue(close.mode & 0o111)
            readme = tf.extractfile(f"close-agent-{ver}-linux-aarch64/README.md").read().decode()
            self.assertIn(f"Close Agent {ver}", readme)
            self.assertNotIn("@VERSION@", readme)
            info = tf.extractfile(f"close-agent-{ver}-linux-aarch64/build-info.json").read().decode()
            self.assertIn('"target": "aarch64-unknown-linux-gnu"', info)
            self.assertIn('"git_dirty":', info)
            self.assertIn('"built_at": "2026-01-01T00:00:00Z"', info)

    def test_python_deb_control_and_data_layout(self):
        out = self.tmp / "out"
        self.package("linux-aarch64", out, builder="python")
        ver = self.version()
        members = read_ar((out / f"Close-Agent-{ver}-linux-aarch64.deb").read_bytes())
        self.assertEqual(list(members), ["debian-binary", "control.tar.gz", "data.tar.gz"])
        self.assertEqual(int.from_bytes(members["control.tar.gz"][4:8], "little"), 0)
        self.assertEqual(int.from_bytes(members["data.tar.gz"][4:8], "little"), 0)
        with tarfile.open(fileobj=io.BytesIO(unpack_deb_tar("control.tar.gz", members["control.tar.gz"]))) as tf:
            control = tf.extractfile("./control").read().decode()
        self.assertIn("Package: close-agent", control)
        self.assertIn(f"Version: {ver}", control)
        self.assertIn("Architecture: arm64", control)
        with tarfile.open(fileobj=io.BytesIO(unpack_deb_tar("data.tar.gz", members["data.tar.gz"]))) as tf:
            names = tf.getnames()
            self.assertIn("./opt/close-agent/close", names)
            link = tf.getmember("./usr/bin/close")
            self.assertTrue(link.issym())
            self.assertEqual(link.linkname, "/opt/close-agent/close")

    def test_dpkg_deb_builder_layout_is_accepted_and_gets_epoch(self):
        # Ubuntu CI has dpkg-deb, which writes control/data.tar.xz (or zst).
        # The test parser accepts that layout and the script exports the
        # resolved SOURCE_DATE_EPOCH into the builder's environment.
        fake_bin = self.tmp / "fakebin"
        fake_bin.mkdir()
        fake = fake_bin / "dpkg-deb"
        fake.write_text(FAKE_DPKG_DEB, encoding="utf-8")
        fake.chmod(0o755)
        log = self.tmp / "dpkg-epoch.txt"
        out = self.tmp / "out-dpkg"
        env = {
            "PATH": str(fake_bin) + os.pathsep + os.environ.get("PATH", ""),
            "FAKE_DPKG_LOG": str(log),
        }
        self.package("linux-aarch64", out, builder="dpkg", extra_env=env)
        self.assertEqual(log.read_text(encoding="utf-8"), EPOCH)
        ver = self.version()
        members = read_ar((out / f"Close-Agent-{ver}-linux-aarch64.deb").read_bytes())
        self.assertEqual(list(members), ["debian-binary", "control.tar.xz", "data.tar.xz"])
        control_member = find_deb_tar(members, "control")
        data_member = find_deb_tar(members, "data")
        with tarfile.open(fileobj=io.BytesIO(unpack_deb_tar(control_member, members[control_member]))) as tf:
            control = tf.extractfile("./control").read().decode()
        self.assertIn("Architecture: arm64", control)
        with tarfile.open(fileobj=io.BytesIO(unpack_deb_tar(data_member, members[data_member]))) as tf:
            self.assertIn("./opt/close-agent/close", tf.getnames())

    def test_invalid_deb_builder_is_rejected(self):
        r = run(
            ["bash", str(PACKAGE), "linux-aarch64", "--from", str(self.inp), "--out", str(self.tmp / "bad")],
            env={"SOURCE_DATE_EPOCH": EPOCH, "CLOSE_DEB_BUILDER": "bogus"},
        )
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("CLOSE_DEB_BUILDER", r.stderr)

    def test_windows_zip_is_byte_reproducible(self):
        a, b = self.tmp / "wa", self.tmp / "wb"
        self.package("windows-x86_64", a)
        self.package("windows-x86_64", b)
        ver = self.version()
        name = f"Close-Agent-{ver}-windows-x86_64.zip"
        self.assertEqual((a / name).read_bytes(), (b / name).read_bytes())
        with zipfile.ZipFile(a / name) as z:
            info = z.getinfo(f"close-agent-{ver}-windows-x86_64/close.exe")
            self.assertEqual(info.date_time, (2026, 1, 1, 0, 0, 0))
            self.assertEqual(z.read(info), (self.inp / f"Close-Agent-{ver}-windows-x64-cli.exe").read_bytes())
            readme = z.read(f"close-agent-{ver}-windows-x86_64/README.txt").decode()
            self.assertIn(f"Close Agent {ver}", readme)
            self.assertNotIn("@VERSION@", readme)

    def test_packaging_rejects_a_wrong_arch_binary(self):
        # An x86_64-named input that actually carries an aarch64 header must be
        # refused before any archive is written.
        out = self.tmp / "bad"
        ver = self.version()
        (self.inp / f"Close-Agent-{ver}-linux-x86_64-cli").write_bytes(
            elf_header(0xB7) + b"x" * 128
        )
        r = run(
            ["bash", str(PACKAGE), "linux-x86_64", "--from", str(self.inp), "--out", str(out)],
            env={"SOURCE_DATE_EPOCH": EPOCH, "CLOSE_DEB_BUILDER": "python"},
        )
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("does not match", r.stderr)
        self.assertEqual(list(out.glob("Close-Agent-*")) if out.exists() else [], [])

    def test_linux_install_and_uninstall_are_reversible(self):
        out = self.tmp / "out"
        self.package("linux-aarch64", out)
        ver = self.version()
        pkg = self.tmp / "unpacked"
        pkg.mkdir()
        with tarfile.open(out / f"Close-Agent-{ver}-linux-aarch64.tar.gz") as tf:
            tf.extractall(pkg)
        stage = pkg / f"close-agent-{ver}-linux-aarch64"
        prefix, bindir = self.tmp / "prefix", self.tmp / "bin"
        env = {"PREFIX": str(prefix), "BINDIR": str(bindir)}
        r = run(["sh", str(stage / "install.sh")], env=env)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertTrue((prefix / "close").is_file())
        self.assertTrue((bindir / "close").is_symlink())
        self.assertEqual(os.readlink(bindir / "close"), str(prefix / "close"))
        r = run(["sh", str(stage / "install.sh"), "--uninstall"], env=env)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertFalse((prefix / "close").exists())
        self.assertFalse((bindir / "close").is_symlink())


if __name__ == "__main__":
    unittest.main(verbosity=2)
