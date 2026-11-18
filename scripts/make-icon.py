#!/usr/bin/env python3
"""Draw the harness app icon (a dark tile with a session list: status dots + lines) as a
1024x1024 PNG, with no dependencies. Usage: make-icon.py OUT.png"""
import struct, sys, zlib

N = 1024
SS = 2  # supersampling per axis

def rrect(x, y, x0, y0, x1, y1, r):
    """Inside a rounded rectangle?"""
    if x < x0 or x > x1 or y < y0 or y > y1:
        return False
    cx = min(max(x, x0 + r), x1 - r)
    cy = min(max(y, y0 + r), y1 - r)
    return (x - cx) ** 2 + (y - cy) ** 2 <= r * r

TILE = (100, 100, 924, 924, 185)
ROWS = [  # dot colour, line length
    ((0x3f, 0xb9, 0x50), 420),
    ((0xe3, 0xa6, 0x2b), 330),
    ((0xf8, 0x51, 0x49), 380),
]
ROW_Y = [330, 512, 694]
DOT_X, DOT_R = 290, 50
LINE_X0, LINE_H = 380, 56

def sample(x, y):
    """RGBA at a point."""
    if not rrect(x, y, *TILE):
        return (0, 0, 0, 0)
    t = (y - 100) / 824
    bg = (int(0x26 + (0x14 - 0x26) * t), int(0x2d + (0x18 - 0x2d) * t), int(0x3d + (0x22 - 0x3d) * t))
    for (col, length), ry in zip(ROWS, ROW_Y):
        if (x - DOT_X) ** 2 + (y - ry) ** 2 <= DOT_R ** 2:
            return col + (255,)
        if rrect(x, y, LINE_X0, ry - LINE_H / 2, LINE_X0 + length, ry + LINE_H / 2, LINE_H / 2):
            return (0xd8, 0xde, 0xe6, 255)
    return bg + (255,)

def main(out):
    rows = []
    for py in range(N):
        row = bytearray([0])
        for px in range(N):
            acc = [0, 0, 0, 0]
            for sy in range(SS):
                for sx in range(SS):
                    r, g, b, a = sample(px + (sx + 0.5) / SS, py + (sy + 0.5) / SS)
                    acc[0] += r * a; acc[1] += g * a; acc[2] += b * a; acc[3] += a
            a = acc[3]
            if a:
                row += bytes((acc[0] // a, acc[1] // a, acc[2] // a, a // (SS * SS)))
            else:
                row += b"\0\0\0\0"
        rows.append(bytes(row))
    raw = b"".join(rows)
    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", N, N, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")
    open(out, "wb").write(png)

main(sys.argv[1])
