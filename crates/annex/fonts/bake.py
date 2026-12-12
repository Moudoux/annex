"""Bake the status screens' font (crates/annex/src/status/font.bin) from Noto Sans Light.

annex draws its status screens with its own small renderer and no font library (PLAN 7, M3
step 4), so the glyphs are rasterised here once, on the PC, into 8-bit alpha bitmaps with
their metrics. Noto Sans Light is what rtshell's "Inter" resolves to on the Surface.
Licence: SIL OFL 1.1 (fonts/OFL.txt).

Run from the repo root (dev-time only; Pillow is not a dependency of annex):
    uv run --no-project --with pillow python crates/annex/fonts/bake.py

Format (little endian), read by status/font.rs:
    "AFNT" u8 version=1, u8 sizes
    per size: u16 px, i16 ascent, i16 descent, u16 glyphs
        per glyph: u32 char, u16 advance (1/64 px), i16 left, i16 top (bitmap top
        relative to the baseline, up is negative), u16 width, u16 height, u32 offset
    then all bitmaps (alpha, row-major, width x height), offsets relative to this start.
"""

import struct
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

FONT = "/usr/share/fonts/noto/NotoSans-Light.ttf"
ASCII = [chr(c) for c in range(32, 127)] + ["…", "’"]
# (pixel size, characters): body text, headings, the pairing code.
SIZES = [(22, ASCII), (36, ASCII), (160, list("0123456789"))]
OUT = Path(__file__).resolve().parent.parent / "src" / "status" / "font.bin"


def main() -> None:
    head = bytearray(b"AFNT" + bytes([1, len(SIZES)]))
    bitmaps = bytearray()
    for px, chars in SIZES:
        font = ImageFont.truetype(FONT, px)
        ascent, descent = font.getmetrics()
        head += struct.pack("<Hhh H", px, ascent, descent, len(chars))
        for ch in chars:
            x0, y0, x1, y1 = font.getbbox(ch, anchor="ls")
            w, h = max(x1 - x0, 0), max(y1 - y0, 0)
            adv = round(font.getlength(ch) * 64)
            offset = len(bitmaps)
            if w and h:
                img = Image.new("L", (w, h), 0)
                ImageDraw.Draw(img).text(
                    (-x0, -y0), ch, font=font, fill=255, anchor="ls"
                )
                bitmaps += img.tobytes()
            head += struct.pack("<IHhhHHI", ord(ch), adv, x0, y0, w, h, offset)
    OUT.write_bytes(bytes(head + bitmaps))
    print(f"{OUT}: {len(head) + len(bitmaps)} bytes", file=sys.stderr)


if __name__ == "__main__":
    main()
