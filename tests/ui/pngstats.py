"""Minimal PNG stats (no Pillow in this environment).
Reports ink coverage per region so a blank/white panel is caught objectively.
"""
import glob
import os
import struct
import sys
import zlib


def decode(path):
    data = open(path, "rb").read()
    w, h = struct.unpack(">II", data[16:24])
    bitdepth, colortype = data[24], data[25]
    assert bitdepth == 8 and colortype in (2, 6), (bitdepth, colortype)
    bpp = 4 if colortype == 6 else 3
    i = 8
    idat = b""
    while i < len(data):
        ln = struct.unpack(">I", data[i : i + 4])[0]
        typ = data[i + 4 : i + 8]
        if typ == b"IDAT":
            idat += data[i + 8 : i + 8 + ln]
        i += 12 + ln
    raw = zlib.decompress(idat)
    stride = w * bpp
    out = bytearray(h * stride)
    prev = bytearray(stride)
    pos = 0
    for y in range(h):
        f = raw[pos]
        pos += 1
        line = bytearray(raw[pos : pos + stride])
        pos += stride
        if f == 1:
            for x in range(bpp, stride):
                line[x] = (line[x] + line[x - bpp]) & 0xFF
        elif f == 2:
            for x in range(stride):
                line[x] = (line[x] + prev[x]) & 0xFF
        elif f == 3:
            for x in range(stride):
                a = line[x - bpp] if x >= bpp else 0
                line[x] = (line[x] + ((a + prev[x]) >> 1)) & 0xFF
        elif f == 4:
            for x in range(stride):
                a = line[x - bpp] if x >= bpp else 0
                b = prev[x]
                c = prev[x - bpp] if x >= bpp else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                line[x] = (line[x] + pr) & 0xFF
        out[y * stride : (y + 1) * stride] = line
        prev = line
    return w, h, bpp, out


def ink(img, box):
    w, h, bpp, buf = img
    x0, y0, x1, y1 = box
    x0, y0 = max(0, x0), max(0, y0)
    x1, y1 = min(w, x1), min(h, y1)
    total = 0
    dark = 0
    for y in range(y0, y1, 3):
        base = y * w * bpp
        for x in range(x0, x1, 3):
            o = base + x * bpp
            r, g, b = buf[o], buf[o + 1], buf[o + 2]
            total += 1
            if r < 244 or g < 244 or b < 244:
                dark += 1
    return round(100.0 * dark / max(1, total), 1)


def main(pattern):
    for f in sorted(glob.glob(pattern)):
        img = decode(f)
        w, h = img[0], img[1]
        right = ink(img, (w - 1040, 120, w - 20, h - 80))
        left = ink(img, (40, 120, int(w * 0.58), h - 80))
        print(f"{os.path.basename(f):26s} {w}x{h} ink% chat={left:5} panel={right:5}")


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "/tmp/wkshots/*.png")
