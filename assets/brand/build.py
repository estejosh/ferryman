"""Ferryman brand set, built from Josh's logo sheet (source/ferryman-logo-sheet.png).

The sheet holds three pieces side by side: the app icon on its navy tile, the logo
(mark + "ferryman"), and the white version on the tile. This script cuts each piece out,
traces it to SVG, and renders every size and format from the SVGs:

    python3 build.py      # needs Pillow, numpy, vtracer (pip) and rsvg-convert

To change the logo, replace the sheet and re-run. Do not hand-edit svg/, png/ or icons/.
"""
import os
import re
import struct
import subprocess

import numpy as np
import vtracer
from PIL import Image, ImageDraw

HERE = os.path.dirname(os.path.abspath(__file__))
os.chdir(HERE)
for d in ("svg", "png", "icons", "preview", "work"):
    os.makedirs(d, exist_ok=True)
SHEET = Image.open("source/ferryman-logo-sheet.png").convert("RGBA")
# Where each piece sits on the sheet (left, top, right, bottom), with a little margin.
ICON, LOGO, WHITE = (44, 107, 543, 627), (590, 240, 1580, 512), (1629, 109, 2129, 629)
TRACE = dict(colormode="color", hierarchical="stacked", mode="spline", corner_threshold=60,
             length_threshold=4.0, splice_threshold=45, path_precision=3)


def lum(hexcolour):
    r, g, b = (int(hexcolour[i:i + 2], 16) for i in (1, 3, 5))
    return 0.3 * r + 0.59 * g + 0.11 * b


def tile(box, out):
    """A piece on its rounded tile: the white sheet around the corners becomes transparent."""
    im = SHEET.crop(box)
    for xy in ((0, 0), (im.width - 1, 0), (0, im.height - 1), (im.width - 1, im.height - 1)):
        ImageDraw.floodfill(im, xy, (255, 0, 255, 255), thresh=40)
    a = np.asarray(im).copy()
    a[(a[..., 0] == 255) & (a[..., 1] == 0) & (a[..., 2] == 255)] = (0, 0, 0, 0)
    Image.fromarray(a).save(f"work/{out}.png")
    vtracer.convert_image_to_svg_py(f"work/{out}.png", f"svg/{out}.svg", filter_speckle=6,
                                    color_precision=6, layer_difference=24, **TRACE)


def logo():
    """The logo on a transparent background: trace on white, then drop the white shapes."""
    SHEET.crop(LOGO).convert("RGB").save("work/logo.png")
    vtracer.convert_image_to_svg_py("work/logo.png", "work/logo.svg", filter_speckle=8,
                                    color_precision=6, layer_difference=24, **TRACE)
    s = open("work/logo.svg").read()
    paths = [p for p in re.findall(r"<path[^>]*/>", s)
             if lum(re.search(r'fill="(#[0-9A-Fa-f]{6})"', p).group(1)) < 225]
    light = s[:s.index("<path")] + "\n".join(paths) + "\n</svg>\n"
    open("svg/ferryman-logo.svg", "w").write(light)
    # For dark backgrounds: the navy figure, boat and word turn cream; water and lantern stay.
    dark = re.sub(r'fill="(#[0-9A-Fa-f]{6})"',
                  lambda m: 'fill="#F5F1E6"' if lum(m.group(1)) < 90 else m.group(0), light)
    open("svg/ferryman-logo-dark.svg", "w").write(dark)


tile(ICON, "ferryman-mark")
tile(WHITE, "ferryman-mark-white")
logo()
# The tile carries its own background, so it is the same art on light and dark. The old
# names are kept as copies so nothing that already points at them breaks.
mark = open("svg/ferryman-mark.svg").read()
for name in ("ferryman-mark-dark", "ferryman-mark-logo", "ferryman-mark-logo-dark",
             "ferryman-mark-small", "ferryman-mark-small-dark"):
    open(f"svg/{name}.svg", "w").write(mark)


def render(src, n, out):
    """Square n x n PNG: the tile, height-fitted and centred (the tile is a touch taller than wide)."""
    subprocess.run(["rsvg-convert", "-h", str(n), src, "-o", "work/_r.png"], check=True)
    im = Image.open("work/_r.png").convert("RGBA")
    canvas = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    canvas.paste(im, ((n - im.width) // 2, 0), im)
    canvas.save(out)


SIZES = (16, 20, 24, 32, 48, 64, 128, 256, 512, 1024)
for n in SIZES:
    for suffix in ("", "-dark"):
        render("svg/ferryman-mark.svg", n, f"png/ferryman-{n}{suffix}.png")


def ico(out, suffix=""):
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
Image.open("png/ferryman-1024.png").save("icons/ferryman.icns")

# Contact sheet: the icon at every size, then the logo on light and on dark.
row = [Image.open(f"png/ferryman-{n}.png") for n in (16, 24, 32, 48, 128, 256)]
subprocess.run(["rsvg-convert", "-h", "200", "svg/ferryman-logo.svg", "-o", "work/l.png"], check=True)
subprocess.run(["rsvg-convert", "-h", "200", "svg/ferryman-logo-dark.svg", "-o", "work/d.png"], check=True)
lt, dk = Image.open("work/l.png"), Image.open("work/d.png")
w = max(sum(i.width + 20 for i in row), lt.width) + 40
sheet = Image.new("RGBA", (w, 760), (236, 236, 236, 255))
x = 20
for i in row:
    sheet.paste(i, (x, 276 - i.height), i)
    x += i.width + 20
sheet.paste(lt, (20, 300), lt)
sheet.paste(Image.new("RGBA", (w, 240), (16, 32, 58, 255)), (0, 520))
sheet.paste(dk, (20, 540), dk)
sheet.save("preview/sheet.png")
print("ok")
