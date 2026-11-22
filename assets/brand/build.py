"""Ferryman brand set: the ferryman poling his punt, lantern at the bow.

Everything in svg/, png/ and icons/ is generated from the numbers in this file:

    python3 build.py

Needs fontTools and Pillow (pip) and rsvg-convert (librsvg) on PATH. The wordmark is
Poppins SemiBold (font/, SIL OFL), converted to outlines, so nothing needs installing
to render the SVGs.
"""
import os
import struct
import subprocess
from fontTools.ttLib import TTFont
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen

NAVY, TEAL, CREAM, GOLD, WHITE = "#10203A", "#20808C", "#F0E8D6", "#E8B048", "#FFFFFF"
HERE = os.path.dirname(os.path.abspath(__file__))
os.chdir(HERE)
for d in ("svg", "png", "icons", "preview"):
    os.makedirs(d, exist_ok=True)


def scene(fig, water, lamp, post=None, small=False):
    """The ferryman on his punt, in a 512 box. fig = figure/boat colour."""
    post = post or fig
    w = 22 if small else 16
    waves = (f'<path d="M112 404 q36 -18 72 0 t72 0 t72 0 t72 0" fill="none" stroke="{water}" '
             f'stroke-width="{w}" stroke-linecap="round"/>')
    if not small:
        waves += (f'<path d="M140 438 q29 -14 58 0 t58 0 t58 0 t58 0" fill="none" stroke="{water}" '
                  f'stroke-width="{w}" stroke-linecap="round"/>')
    hull = f'<path d="M92 318 L420 318 L394 370 Q390 378 380 378 L136 378 Q126 378 121 370 Z" fill="{fig}"/>'
    # the lantern: a post at the bow, an arm, one solid lantern (no bars)
    lantern = (f'<path d="M392 320 V226 H426" fill="none" stroke="{post}" stroke-width="12" '
               f'stroke-linecap="round" stroke-linejoin="round"/>'
               f'<rect x="410" y="236" width="34" height="44" rx="9" fill="{lamp}"/>'
               f'<rect x="418" y="228" width="18" height="10" rx="3" fill="{lamp}"/>')
    if small:
        pole = f'<line x1="214" y1="150" x2="126" y2="444" stroke="{fig}" stroke-width="22" stroke-linecap="round"/>'
        return waves + pole + hull + lantern.replace('stroke-width="12"', 'stroke-width="18"')
    # pole: held at his left, driven down behind the stern into the water, clear of his body
    pole = f'<line x1="196" y1="104" x2="102" y2="444" stroke="{fig}" stroke-width="14" stroke-linecap="round"/>'
    # figure: bare head, plain coat, both arms reaching back to the pole
    figure = (
        f'<circle cx="234" cy="150" r="22" fill="{fig}"/>'
        f'<path d="M208 186 Q234 174 260 186 L268 258 Q268 266 260 266 L252 266 L250 318 L234 318 '
        f'L232 276 L230 318 L214 318 L212 266 L206 266 Q198 266 198 258 Z" fill="{fig}"/>'
        f'<path d="M214 196 L180 190" stroke="{fig}" stroke-width="15" stroke-linecap="round"/>'
        f'<path d="M216 224 L172 232" stroke="{fig}" stroke-width="15" stroke-linecap="round"/>'
    )
    return waves + pole + figure + hull + lantern


def tile(inner, bg=NAVY):
    return f'<rect x="0" y="0" width="512" height="512" rx="112" fill="{bg}"/>' + inner


def svg(body, w=512, h=512, vb=None):
    vb = vb or f"0 0 {w} {h}"
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{vb}" width="{w}" height="{h}">'
            f'{body}</svg>\n')


def wordmark(text="ferryman", size=230, fill=NAVY):
    f = TTFont("font/poppins-latin-600-normal.woff")
    gs, cmap, hmtx = f.getGlyphSet(), f.getBestCmap(), f["hmtx"]
    s = size / f["head"].unitsPerEm
    x, paths = 0, []
    for ch in text:
        g = cmap[ord(ch)]
        pen = SVGPathPen(gs)
        gs[g].draw(TransformPen(pen, (s, 0, 0, -s, x, 0)))
        paths.append(pen.getCommands())
        x += hmtx[g][0] * s
    return f'<path d="{" ".join(paths)}" fill="{fill}"/>', x


def write(name, data):
    with open(f"svg/{name}.svg", "w") as f:
        f.write(data)


def lockup(fig, water, lamp, text_fill):
    text, tw = wordmark(fill=text_fill)
    gap = 56
    w = int(512 + gap + tw + 24)
    body = f'<g>{scene(fig, water, lamp)}</g><g transform="translate({512 + gap},330)">{text}</g>'
    return svg(body, w // 2, 256, vb=f"0 0 {w} 512")


# The mark: one tile, full colour. The tile carries its own background, so the same art
# works on light and dark; the -dark names are kept so nothing that points at them breaks.
FULL = svg(tile(scene(CREAM, TEAL, GOLD)))
SMALL = svg(tile(scene(CREAM, TEAL, GOLD, small=True)))  # 16-24 px: no figure, thicker lines
for name in ("ferryman-mark", "ferryman-mark-dark", "ferryman-mark-logo", "ferryman-mark-logo-dark"):
    write(name, FULL)
for name in ("ferryman-mark-small", "ferryman-mark-small-dark"):
    write(name, SMALL)
# One colour, no tile, for print and platforms that flatten icons.
write("ferryman-mono-white", svg(scene(WHITE, WHITE, WHITE)))
write("ferryman-mono-navy", svg(scene(NAVY, NAVY, NAVY)))
# Logo (README header, site): mark + wordmark. Light: navy figure. Dark: cream figure, white text.
write("ferryman-logo", lockup(NAVY, TEAL, GOLD, NAVY))
write("ferryman-logo-dark", lockup(CREAM, TEAL, GOLD, WHITE))


def render(src, size, out):
    subprocess.run(["rsvg-convert", "-w", str(size), "-h", str(size), src, "-o", out], check=True)


SIZES = (16, 20, 24, 32, 48, 64, 128, 256, 512, 1024)
for n in SIZES:
    src = "svg/ferryman-mark-small.svg" if n < 32 else "svg/ferryman-mark.svg"
    for suffix in ("", "-dark"):
        render(src, n, f"png/ferryman-{n}{suffix}.png")


def ico(out, suffix=""):
    """Each size embeds art drawn for it (small art below 32 px), not one image resampled."""
    sizes = [16, 20, 24, 32, 48, 64, 128, 256]
    blobs = [open(f"png/ferryman-{n}{suffix}.png", "rb").read() for n in sizes]
    head, off, entries = struct.pack("<HHH", 0, 1, len(sizes)), 6 + 16 * len(sizes), b""
    for n, b in zip(sizes, blobs):
        entries += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(b), off)
        off += len(b)
    with open(out, "wb") as f:
        f.write(head + entries + b"".join(blobs))


ico("icons/ferryman.ico")
ico("icons/ferryman-dark.ico", "-dark")

from PIL import Image  # noqa: E402

Image.open("png/ferryman-1024.png").save("icons/ferryman.icns")

# Contact sheet for review.
row = [Image.open(f"png/ferryman-{n}.png").convert("RGBA") for n in (16, 24, 32, 48, 128, 256)]
lock = "preview/_logo.png"
subprocess.run(["rsvg-convert", "-h", "256", "svg/ferryman-logo.svg", "-o", lock], check=True)
lk = Image.open(lock).convert("RGBA")
sheet = Image.new("RGBA", (max(sum(i.width for i in row) + 20 * len(row), lk.width) + 40, 600), (236, 236, 236, 255))
x = 20
for i in row:
    sheet.paste(i, (x, 20 + 256 - i.height), i)
    x += i.width + 20
sheet.paste(lk, (20, 320), lk)
sheet.save("preview/sheet.png")
os.remove(lock)
print("ok")
