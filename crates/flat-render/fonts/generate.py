"""Rebuild the subtitle bitmap subset from GNU Unifont 15.1.01 with Pillow.

Usage: python3 generate.py /usr/share/fonts/opentype/unifont
Each range has a little-endian start and exclusive end followed by
33 bytes per glyph: advance, then 16 rows of 16 bits (left pixel first).
"""
from pathlib import Path
import struct
import sys

from PIL import ImageFont

root = Path(sys.argv[1])
jp = ImageFont.truetype(root / "unifont_jp.otf", 16)
upper = ImageFont.truetype(root / "unifont_upper.otf", 16)
ranges = [
    (0x20, 0x250), (0x2000, 0x2070), (0x3000, 0x3100),
    (0x4E00, 0xA000), (0xAC00, 0xD7B0), (0xFF00, 0x10000),
    (0x1F300, 0x1FB00),
]
with Path(__file__).with_name("subtitle.bin").open("wb") as out:
    for start, end in ranges:
        out.write(struct.pack("<II", start, end))
        font = upper if start > 0xFFFF else jp
        for code in range(start, end):
            char = chr(code)
            mask, (left, top) = font.getmask2(char, mode="1")
            width, height = mask.size
            rows = [0] * 16
            for y in range(height):
                for x in range(width):
                    if mask[y * width + x] and 0 <= x + left < 16 and 0 <= y + top < 16:
                        rows[y + top] |= 1 << (x + left)
            out.write(struct.pack("<B16H", int(font.getlength(char)), *rows))
