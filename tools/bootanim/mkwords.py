"""Build assets/zarus.bin (\\ZARUS\\ANIM.BIN): the words of the start-up and shutdown
screens. The sun, its glow and the line are drawn by the OS itself (src/bootanim.rs).

usage: python tools/bootanim/mkwords.py      (from the repo root)

Text is Inter (SIL OFL 1.1, fonts/inter/LICENSE.txt) as alpha masks, sized for a
1200-pixel-high screen.

Format: b"LZA1", u16 count, then per entry: 8-byte name, u8 kind (1 = alpha mask),
u16 w, u16 h, i16 x, i16 y (top left relative to the pen on the baseline), u32 length,
zlib data.
"""
import struct, zlib
from PIL import Image, ImageDraw, ImageFont

OVER = 8  # drawn this much larger, then averaged down (letters sit between pixels)


def mask(parts, size, spacing=0.0):
    """`parts`: [(text, Inter style)] on one line; `spacing` in ems between letters."""
    im = Image.new('L', (900 * OVER, 200 * OVER), 0)
    d = ImageDraw.Draw(im)
    x0, base = 20 * OVER, 140 * OVER
    x = x0
    for text, style in parts:
        f = ImageFont.truetype(f'/usr/share/fonts/opentype/inter/Inter-{style}.otf', size * OVER)
        for i, ch in enumerate(text):
            # Keeps the font's kerning between neighbours.
            at = f.getlength(text[:i + 1]) - f.getlength(ch) + spacing * size * OVER * i
            d.text((x + at, base), ch, font=f, fill=255, anchor='ls')
        x += f.getlength(text) + spacing * size * OVER * len(text)
    im = im.resize((900, 200), Image.BOX)
    l, t, r, b = im.getbbox()
    return im.crop((l, t, r, b)), l - 20, t - 140


def main():
    out = []
    for name, m in [
        ('NAME', mask([('Zarus', 'SemiBold'), (' OS', 'Light')], 92, -0.02)),
        ('DOWN', mask([('Shutting down', 'Regular')], 30)),
        ('RESTART', mask([('Restarting', 'Regular')], 30)),
    ]:
        im, x, y = m
        z = zlib.compress(im.tobytes(), 9)
        out.append(struct.pack('<8sBHHhhI', name.encode(), 1, im.width, im.height, x, y, len(z)) + z)
    blob = b'LZA1' + struct.pack('<H', len(out)) + b''.join(out)
    open('assets/zarus.bin', 'wb').write(blob)
    print(len(out), 'entries,', len(blob), 'bytes')


if __name__ == '__main__':
    main()
