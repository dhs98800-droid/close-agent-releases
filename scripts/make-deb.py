#!/usr/bin/env python3
"""Build a Debian .deb package with only the Python standard library.

Usage: make-deb.py <stage-dir> <package> <version> <arch> <out.deb>

The stage directory holds the files to install (close, close-mcp, README.md,
LICENSE, build-info.json). They are placed under /opt/<package>/; every
executable named close or close-mcp is linked into /usr/bin. No maintainer
scripts are needed because the payload is self-contained.
"""
import gzip
import io
import os
import sys
import tarfile

EXES = ("close", "close-mcp")
MTIME = 0


def _info(name, kind, mode, size=0, link=""):
    ti = tarfile.TarInfo(name)
    ti.type = kind
    ti.mode = mode
    ti.uid = 0
    ti.gid = 0
    ti.uname = "root"
    ti.gname = "root"
    ti.mtime = MTIME
    ti.size = size
    if link:
        ti.linkname = link
    return ti


# v5.3.1 (B-10): the gzip member must be byte-identical across runs, so the
# gzip header carries mtime=0 and a fixed compression level instead of the
# current time. tarfile.open(mode="w:gz") writes the wall clock into the
# gzip header and made every .deb differ byte-for-byte between builds.
def tar_gz(entries):
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.GNU_FORMAT) as tf:
        for kind, name, payload, mode in entries:
            if kind == "dir":
                tf.addfile(_info(name, tarfile.DIRTYPE, 0o755))
            elif kind == "file":
                tf.addfile(_info(name, tarfile.REGTYPE, mode, size=len(payload)), io.BytesIO(payload))
            elif kind == "link":
                tf.addfile(_info(name, tarfile.SYMTYPE, 0o777, link=payload))
    out = io.BytesIO()
    with gzip.GzipFile(fileobj=out, mode="wb", compresslevel=9, mtime=0) as gz:
        gz.write(raw.getvalue())
    return out.getvalue()


def ar_member(name, data):
    header = ("%-16s%-12d%-6d%-6d%-8s%-10d`\n" % (
        name, 0, 0, 0, "100644", len(data))).encode("ascii")
    out = header + data
    if len(data) % 2:
        out += b"\n"
    return out


def main():
    if len(sys.argv) != 6:
        sys.exit("usage: make-deb.py <stage-dir> <package> <version> <arch> <out.deb>")
    stage, package, version, arch, out = sys.argv[1:6]
    if not os.path.isdir(stage) or not os.path.isfile(os.path.join(stage, "close")):
        sys.exit("make-deb: stage dir must contain a close binary: %s" % stage)

    names = sorted(os.listdir(stage))
    files = [n for n in names if os.path.isfile(os.path.join(stage, n))]
    installed_size = sum(os.path.getsize(os.path.join(stage, n)) for n in files) // 1024

    control = (
        "Package: %s\n"
        "Version: %s\n"
        "Section: devel\n"
        "Priority: optional\n"
        "Architecture: %s\n"
        "Maintainer: NullVektor <noreply@nullvektor.invalid>\n"
        "Installed-Size: %d\n"
        "Description: Close Agent command-line front end (close CLI/TUI)\n"
        " Standalone close CLI and terminal UI with the close-mcp companion.\n"
        " The desktop GUI is an optional front end and is not included.\n"
    ) % (package, version, arch, installed_size)
    control_bytes = control.encode("utf-8")

    data_entries = [
        ("dir", "./", None, 0o755),
        ("dir", "./opt/", None, 0o755),
        ("dir", "./opt/%s/" % package, None, 0o755),
    ]
    for n in files:
        mode = 0o755 if n in EXES else 0o644
        with open(os.path.join(stage, n), "rb") as fh:
            data_entries.append(("file", "./opt/%s/%s" % (package, n), fh.read(), mode))
    data_entries.append(("dir", "./usr/", None, 0o755))
    data_entries.append(("dir", "./usr/bin/", None, 0o755))
    for n in EXES:
        if n in files:
            data_entries.append((
                "link", "./usr/bin/%s" % n, "/opt/%s/%s" % (package, n), 0o777))

    control_entries = [
        ("dir", "./", None, 0o755),
        ("file", "./control", control_bytes, 0o644),
    ]
    control_gz = tar_gz(control_entries)
    data_gz = tar_gz(data_entries)

    deb = b"!<arch>\n"
    deb += ar_member("debian-binary", b"2.0\n")
    deb += ar_member("control.tar.gz", control_gz)
    deb += ar_member("data.tar.gz", data_gz)
    os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
    with open(out, "wb") as fh:
        fh.write(deb)
    print(out)


if __name__ == "__main__":
    main()
