#!/usr/bin/env python3
"""Verify that a cross-built executable really targets the requested triple.

Usage: verify-binary-arch.py <file> <expected-triple>

A build that exits 0 can still leave the wrong artifact behind: a stale
binary in the target directory, a copy step that picked the wrong file, or a
linker that silently produced a host binary. This reads the executable
header directly and refuses the file when the machine type does not match
the triple that was requested.

ELF  : e_ident[EI_CLASS] == 2 (64-bit) and e_machine.
  EM_X86_64 (0x3e)  -> x86_64
  EM_AARCH64 (0xb7) -> aarch64
PE   : MZ header, PE\0\0 signature, Machine field.
  IMAGE_FILE_MACHINE_AMD64 (0x8664) -> x86_64

Exit 0 = the file matches; exit 1 = mismatch or unreadable header.
"""
import struct
import sys

ELF_MACHINE = {0x03: "x86", 0x3E: "x86_64", 0xB7: "aarch64"}
PE_MACHINE = {0x014C: "x86", 0x8664: "x86_64", 0xAA64: "aarch64"}


def detect(path):
    with open(path, "rb") as fh:
        head = fh.read(0x400)
        if head[:4] == b"\x7fELF":
            if len(head) < 20:
                return ("elf", None)
            ei_class = head[4]
            endian = "<" if head[5] == 1 else ">"
            machine = struct.unpack(endian + "H", head[18:20])[0]
            arch = ELF_MACHINE.get(machine, "machine-0x%x" % machine)
            if ei_class != 2:
                # A 32-bit ELF is never a valid result for any triple this
                # script checks, so report it as a class mismatch.
                return ("elf32", arch)
            return ("elf", arch)
        if head[:2] == b"MZ":
            if len(head) < 0x40:
                return ("pe", None)
            pe_off = struct.unpack("<I", head[0x3C:0x40])[0]
            fh.seek(pe_off)
            sig = fh.read(4)
            if sig != b"PE\x00\x00":
                return ("pe", None)
            machine = struct.unpack("<H", fh.read(2)[0:2])[0]
            return ("pe", PE_MACHINE.get(machine, "machine-0x%x" % machine))
    return (None, None)


def expected_arch(triple):
    """The machine architecture a triple must produce, or None for "any"."""

    if "aarch64" in triple or "arm64" in triple:
        return "aarch64"
    if "x86_64" in triple or "amd64" in triple:
        return "x86_64"
    if triple.endswith("-apple-darwin"):
        return None
    return None


def main(argv):
    if len(argv) != 3:
        sys.exit("usage: verify-binary-arch.py <file> <expected-triple>")
    path, triple = argv[1], argv[2]
    kind, arch = detect(path)
    if kind is None:
        print("FAIL %s: not an ELF or PE executable" % path, file=sys.stderr)
        return 1
    if arch is None:
        print("FAIL %s: %s header is truncated" % (path, kind), file=sys.stderr)
        return 1
    if kind == "elf32":
        print("FAIL %s: 32-bit ELF is not a valid 64-bit target" % path, file=sys.stderr)
        return 1
    want = expected_arch(triple)
    if want is not None and arch != want:
        print("FAIL %s: %s architecture %s does not match %s"
              % (path, kind, arch, triple), file=sys.stderr)
        return 1
    print("ok %s: %s %s (expected %s)" % (path, kind, arch, triple))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
