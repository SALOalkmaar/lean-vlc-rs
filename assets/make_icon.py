"""Builds assets/app.ico from the Lean PDF Reader icon: red -> orange, "PDF" -> "VLC".

The source icon is a slanted sheet (body + lighter folded corner, together an
"L" for Lean) with white text. This script recolors the 256 px image along the
red-to-white axis (so the folded corner keeps its lighter tint), paints the old
text out, draws "VLC" in the same font/size/position, and writes all icon sizes.

    python assets/make_icon.py [path/to/pdf-reader/assets/app.ico]

Needs Pillow. Afterwards rebuild the resource (Windows SDK):
    rc /nologo /fo assets\\app.res assets\\app.rc
"""

import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

SRC = Path(sys.argv[1] if len(sys.argv) > 1 else r"C:\Dev\pdf-reader\assets\app.ico")
OUT = Path(__file__).with_name("app.ico")

RED = (229, 50, 45)          # body color of the source icon
ORANGE = (245, 124, 0)       # new body color
WHITE = (255, 255, 255)
TEXT_BOX = (31, 140, 205, 205)  # bounding box of the white "PDF" in the 256 px source
TEXT_TOP = 130               # below this row the sheet holds only body + text (no folded corner)
FONT = "C:/Windows/Fonts/segoeuib.ttf"  # closest match to the source lettering
SIZES = [16, 20, 24, 32, 40, 48, 64, 256]


def tint(t: float) -> tuple[int, int, int]:
    """Orange mixed with white by t (0 = orange, 1 = white)."""
    return tuple(round(o + t * (w - o)) for o, w in zip(ORANGE, WHITE))


def whiteness(rgb) -> float:
    """Position of a source pixel on the red -> white axis (uses green, the most spread channel)."""
    return max(0.0, min(1.0, (rgb[1] - RED[1]) / (WHITE[1] - RED[1])))


def main() -> None:
    src = Image.open(SRC)
    src.size = (256, 256)
    src = src.convert("RGBA")
    w, h = src.size
    sp = src.load()

    # 1. Recolor; in the text band the old letters become plain body color.
    base = Image.new("RGBA", (w, h))
    bp = base.load()
    for y in range(h):
        for x in range(w):
            r, g, b, a = sp[x, y]
            if a == 0:
                continue
            t = 0.0 if y >= TEXT_TOP else whiteness((r, g, b))
            bp[x, y] = (*tint(t), a)

    # 2. "VLC" at the same cap height and center, rendered at 4x for smooth edges.
    scale = 4
    left, top, right, bottom = TEXT_BOX
    cap = (bottom - top + 1) * scale
    size = cap
    font = ImageFont.truetype(FONT, size)
    for _ in range(40):  # fit the cap height exactly
        l, t, r, b = font.getbbox("VLC")
        if b - t == cap:
            break
        size += 1 if b - t < cap else -1
        font = ImageFont.truetype(FONT, size)
    l, t, r, b = font.getbbox("VLC")
    cx = (left + right + 1) / 2 * scale
    layer = Image.new("L", (w * scale, h * scale))
    ImageDraw.Draw(layer).text((cx - (r - l) / 2 - l, top * scale - t), "VLC", font=font, fill=255)
    text = layer.resize((w, h), Image.LANCZOS)

    # Only on the sheet itself, with the sheet's own alpha.
    white = Image.new("RGBA", (w, h), (*WHITE, 255))
    white.putalpha(Image.composite(text, Image.new("L", (w, h)), base.getchannel("A")))
    master = Image.alpha_composite(base, white)

    master.save(OUT, sizes=[(s, s) for s in SIZES])
    print(f"wrote {OUT} ({', '.join(map(str, SIZES))})")


if __name__ == "__main__":
    main()
