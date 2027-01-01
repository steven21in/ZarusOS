"""Pre-render the fonts a theme can choose (all SIL OFL 1.1, licences in fonts/NAME/)
into the bitmaps the OS draws with: fonts/NAME/NAME.bin. They go to \\ZARUS\\FONTS on
the drive, not into the kernel; Inter, the default, is built in (tools/mkfont.py).

usage: python tools/mkthemefonts.py DIR    (needs pillow, fonttools and brotli)

DIR holds the unpacked npm packages of Fontsource (`npm pack @fontsource/figtree` ...),
each in a folder with its name.

Format: b"LZT1", u32 length of the first part, then three parts: the text as in
mkfont.py (b"LZF1"), the lock screen's digits as in mkclock.py (b"LZC1"), and the font's
outlines, for programs that draw text in any size (apps/common/src/canvas.rs): u32 how
large letters are drawn beside Inter's, in thousandths, u32 length of the regular ones,
u32 length of the semibold ones, then both as TrueType.
"""
import io, os, shutil, struct, sys
from PIL import Image, ImageDraw, ImageFont
from fontTools import merge, subset
from fontTools.ttLib import TTFont

FONTS = {"figtree": "figtree", "grotesk": "space-grotesk", "nunito": "nunito", "serif": "source-serif-4", "soft": "quicksand"}
# Inter as mkfont.py draws it, in parts of the line: where the letters stand, how high
# an x is. The others are made to match, or a page would look smaller in one of them.
BASELINE, X_HEIGHT = 0.80, 0.451
CLOCK_H = 150
# How large mkfont.py's letters are in the line.
INTER = 0.826
# The signs Inter has in apps/common/fonts; what a font here lacks is drawn in Inter.
SIGNS = [*range(32, 127), *range(0xA0, 0x180), *range(0x2013, 0x203B), 0x20AC, 0x20B9, *range(0x2190, 0x2194)]


def glyph(font, ch, h, baseline):
    adv = round(font.getlength(ch))
    x0, _, x1, _ = font.getbbox(ch, anchor="ls")
    x0, x1 = min(x0, 0), max(x1, x0 + 1)
    img = Image.new("L", (x1 - x0, h), 0)
    ImageDraw.Draw(img).text((-x0, baseline), ch, font=font, fill=255, anchor="ls")
    return adv, x0, x1 - x0, img.tobytes()


def outlines(files):
    """Latin and Latin Extended as one small font: letters and widths only, no names (two
    of the licences keep the original's name for the original)."""
    parts = []
    for path in files:
        f = TTFont(path)
        f.flavor = None
        o = subset.Options(layout_features=[], hinting=False, notdef_outline=True, name_IDs=[0, 13, 14], glyph_names=False)
        o.drop_tables += ["GPOS", "GSUB", "GDEF", "STAT", "DSIG", "gasp", "meta"]
        s = subset.Subsetter(o)
        s.populate(unicodes=SIGNS)
        s.subset(f)
        b = io.BytesIO()
        f.save(b)
        b.seek(0)
        parts.append(b)
    out = io.BytesIO()
    merge.Merger().merge(parts).save(out)
    return out.getvalue()


def main(root):
    out_root = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "fonts")
    for name, package in FONTS.items():
        base = os.path.join(root, package, "package")
        weights = []
        for w in (400, 600):
            f = TTFont(os.path.join(base, "files", f"{package}-latin-{w}-normal.woff2"))
            f.flavor = None
            b = io.BytesIO()
            f.save(b)
            weights.append(b.getvalue())
        at = lambda data, size: ImageFont.truetype(io.BytesIO(data), size)
        text = bytearray(b"LZF1")
        for h in (16, 24, 32):
            for data in weights:
                big = at(data, 1000)
                x = -big.getbbox("x", anchor="ls")[1] / 1000
                below = max(big.getbbox(c, anchor="ls")[3] for c in "gjpqy") / 1000
                font = at(data, round(h * min(X_HEIGHT / x, (1 - BASELINE) / below)))
                text.append(h)
                for code in range(32, 127):
                    adv, x0, w, px = glyph(font, chr(code), h, round(h * BASELINE))
                    text += struct.pack("<BbB", adv, x0, w) + px
                scale = round(1000 * min(X_HEIGHT / x, (1 - BASELINE) / below) / INTER)
        lines = [outlines([os.path.join(base, "files", f"{package}-latin{e}-{w}-normal.woff2") for e in ("", "-ext")]) for w in (400, 600)]
        lines = struct.pack("<III", scale, *map(len, lines)) + b"".join(lines)
        big = at(weights[1], 1000)
        # Digits only: they fill the line, but for a little room above and below.
        top, low = min(big.getbbox(c, anchor="ls")[1] for c in "0123456789"), max(big.getbbox(c, anchor="ls")[3] for c in "0123456789")
        size = int(1000 * (CLOCK_H - 2) / (low - top) * 0.88)
        font = at(weights[1], size)
        clock = bytearray(b"LZC1") + struct.pack("<H", CLOCK_H)
        for ch in "0123456789: ":
            adv, x0, w, px = glyph(font, ch, CLOCK_H, 1 - round(top * size / 1000))
            clock += struct.pack("<HhH", adv, x0, w) + px
        d = os.path.join(out_root, name)
        os.makedirs(d, exist_ok=True)
        with open(os.path.join(d, name + ".bin"), "wb") as f:
            f.write(b"LZT1" + struct.pack("<I", len(text)) + text + clock + lines)
        shutil.copy(os.path.join(base, "LICENSE"), os.path.join(d, "LICENSE.txt"))
        print(name, len(text) + len(clock) + len(lines) + 8, "bytes, outlines", len(lines), "at", scale)


main(sys.argv[1])
