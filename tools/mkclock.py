"""Pre-render the lock screen's big clock digits from Inter (SIL OFL 1.1, see
fonts/inter/LICENSE.txt): fonts/inter/clock.bin.

usage: python tools/mkclock.py Inter-SemiBold.otf [height]

Format: b"LZC1", u16 line height, then for each of "0123456789: ": u16 advance,
i16 x offset, u16 width, then width * height alpha bytes (row by row).
"""
import struct, sys
from PIL import Image, ImageDraw, ImageFont

path = sys.argv[1]
h = int(sys.argv[2]) if len(sys.argv) > 2 else 150
# Digits only: no descenders, so the cap height can nearly fill the line.
font = ImageFont.truetype(path, round(h / 0.82))
top = font.getbbox("0", anchor="ls")[1]
out = bytearray(b"LZC1") + struct.pack("<H", h)
for ch in "0123456789: ":
    adv = round(font.getlength(ch))
    x0, _, x1, _ = font.getbbox(ch, anchor="ls")
    x0, x1 = min(x0, 0), max(x1, x0 + 1)
    w = x1 - x0
    img = Image.new("L", (w, h), 0)
    ImageDraw.Draw(img).text((-x0, -top), ch, font=font, fill=255, anchor="ls")
    out += struct.pack("<HhH", adv, x0, w) + img.tobytes()
open("fonts/inter/clock.bin", "wb").write(out)
print(len(out), "bytes")
