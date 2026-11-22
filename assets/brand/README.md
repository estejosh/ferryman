# Ferryman brand assets

The logo is Josh's: a ferryman in a wide-brimmed hat poling a flat boat, a gold lantern
hanging at the bow, two teal waves, on a deep navy tile. His sheet is the master copy:
`source/ferryman-logo-sheet.png` (app icon, logo with the word "ferryman", white version).

Everything else is generated from it:

```
python3 build.py      # needs Pillow, numpy, vtracer (pip) and rsvg-convert
```

`build.py` cuts each piece off the sheet, traces it to SVG, and renders every PNG, ICO and
ICNS from those SVGs. To change the logo, replace the sheet and re-run. Do not hand-edit
`svg/`, `png/` or `icons/`.

## Which file goes where

| Use | File |
|---|---|
| Windows tray / taskbar, desktop shortcuts | `icons/ferryman.ico` |
| macOS app bundle | `icons/ferryman.icns` |
| Linux tray / `.desktop` | `png/ferryman-{16,20,24,32,48,64,128,256}.png` |
| Favicon | `png/ferryman-32.png` (inlined in the dashboard) |
| Avatar (org, repo, store) | `png/ferryman-512.png` / `-1024.png` |
| README header, site, light background | `svg/ferryman-logo.svg` |
| README header, site, dark background | `svg/ferryman-logo-dark.svg` |
| App icon alone | `svg/ferryman-mark.svg` |
| White version on the tile | `svg/ferryman-mark-white.svg` |

The icon sits on its own navy tile, so the same art works on light and dark backgrounds.
The older names (`*-dark`, `*-mark-logo*`, `*-mark-small*`) are kept as copies so nothing
that already points at them breaks.

## Colour

| | Hex | Use |
|---|---|---|
| Deep navy | `#10203A` | tile, figure and word on light |
| Cream | `#F0E8D6` | figure and boat on the tile, logo on dark |
| Teal | `#20808C` | water |
| Gold | `#E8B048` | the lantern |

Tagline stays **private coordination for AI agents**.
