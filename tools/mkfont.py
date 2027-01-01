"""Pre-render the Inter font (SIL OFL 1.1, see fonts/inter/LICENSE.txt) into the
anti-aliased bitmaps the OS draws its desktop text with: fonts/inter/inter.bin.

usage: python tools/mkfont.py Inter-Regular.otf Inter-SemiBold.otf

Format: b"LZF1", then for each line height in (16, 24, 32) and weight (regular,
semibold): u8 line height, then for chars 32..=126: u8 advance, i8 x offset,
u8 width, then width * height alpha bytes (row by row).
"""
import struct, sys
from PIL import Image, ImageDraw, ImageFont

regular, semibold = sys.argv[1], sys.argv[2]
out = bytearray(b"LZF1")
for h in (16, 24, 32):
    for path in (regular, semibold):
        # Inter's ascender + descender is about 1.21 em: fit them in the line.
        font = ImageFont.truetype(path, round(h / 1.21))
        out.append(h)
        for code in range(32, 127):
            ch = chr(code)
            adv = round(font.getlength(ch))
            x0, _, x1, _ = font.getbbox(ch, anchor="la")
            x0, x1 = min(x0, 0), max(x1, x0 + 1)
            w = x1 - x0
            img = Image.new("L", (w, h), 0)
            ImageDraw.Draw(img).text((-x0, 0), ch, font=font, fill=255, anchor="la")
            out += struct.pack("<BbB", adv, x0, w) + img.tobytes()
open("fonts/inter/inter.bin", "wb").write(out)
print(len(out), "bytes")
