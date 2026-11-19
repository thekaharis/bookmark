"""Bookmark's logo: a dog-eared page, drawn on a pixel grid.

Writes, next to this file:
  mark.svg             one-colour mark (currentColor), 24-grid
  icon-light.svg       macOS app icon, 1024 canvas (the logo `cargo xtask icons` renders)
  icon-dark.svg        the same on an ink tile
  icon-light-16.svg    hand-tuned masters for the small icon sizes, so 16/32/64 px
  icon-light-32.svg    stay pixel-sharp instead of being scaled down from 1024
  wordmark.svg         mark + "Bookmark" lockup (if wordmark-pixels.txt exists)

and into site/img/, each drawn for its display size so it stays pixel-exact:
  favicon.svg          16-grid mark, ink on light tabs / paper on dark tabs
  favicon-32.png       fallback for browsers without SVG favicons
  apple-touch-icon.png 180 px, full bleed (iOS rounds the corners itself)
  icon-nav.svg         14-grid full-bleed tile for the 28 px nav icon (2 px per cell)

Run:  python3 assets/brand/logo.py   then   cargo xtask icons
"""

import struct
import zlib
from pathlib import Path

HERE = Path(__file__).parent
SITE_IMG = HERE.parent.parent / "site" / "img"

INK = "#161616"
PAPER = "#f6f6f4"
SHADOW = "#c4c4c0"
NIGHT = "#161616"
NIGHT_PAPER = "#ececea"
NIGHT_SHADOW = "#3a3a39"


# --- pixel layer -------------------------------------------------------------

def rows_to_path(rows, ox=0, oy=0, u=1):
    """`rows`: list of strings or bool lists. Merges each row's runs into rects."""
    d = []
    for y, row in enumerate(rows):
        x, n = 0, len(row)
        while x < n:
            if row[x] in (True, "#"):
                s = x
                while x < n and row[x] in (True, "#"):
                    x += 1
                d.append(f"M{ox + s * u} {oy + y * u}h{(x - s) * u}v{u}h-{(x - s) * u}z")
            else:
                x += 1
    return "".join(d)


def dogear(w, h, page, fold, gap=1):
    """Bit layers for a dog-eared page on a w×h grid.

    page = (x0, y0, x1, y1), exclusive ends. The top-right `fold`×`fold` corner
    is folded down: the part above the diagonal is gone, the flap below it is a
    50% checkerboard, set off from the page by a `gap`-pixel channel.
    Returns (page_bits, flap_bits) as lists of bool rows. Keep (x1 - fold + y0)
    odd, so the checkerboard lands on the flap's diagonal edge and outlines it.
    """
    x0, y0, x1, y1 = page
    fx = x1 - fold  # left edge of the folded corner square
    body, flap = set(), set()
    for y in range(y0, y1):
        for x in range(x0, x1):
            i, j = x - fx, y - y0  # position inside the corner square
            if 0 <= i < fold and 0 <= j < fold:
                if i < j:  # strictly below the diagonal: the flap
                    flap.add((x, y))
                # on or above the diagonal: cut away
            else:
                body.add((x, y))
    # gap: drop page cells within `gap` of the flap (8-neighbourhood)
    near = {(x + dx, y + dy) for x, y in flap for dx in range(-gap, gap + 1) for dy in range(-gap, gap + 1)}
    body -= near
    page_bits = [[(x, y) in body for x in range(w)] for y in range(h)]
    flap_bits = [[(x, y) in flap and (x + y) % 2 == 0 for x in range(w)] for y in range(h)]
    return page_bits, flap_bits


def union(a, b):
    return [[p or q for p, q in zip(ra, rb)] for ra, rb in zip(a, b)]


def shadow_bits(w, h, page, fold):
    """A 1px checkerboard drop shadow along the page's right edge (below the
    fold) and bottom edge. Kept off the fold's gap, where it would read as noise."""
    x0, y0, x1, y1 = page
    cells = {(x1, y) for y in range(y0 + fold + 1, y1 + 1)} | {(x, y1) for x in range(x0 + 1, x1 + 1)}
    return [[(x, y) in cells and (x + y) % 2 == 1 for x in range(w)] for y in range(h)]


# --- the 24-grid mark ----------------------------------------------------------

GRID = 24
PAGE = (5, 2, 20, 22)  # 15 × 20
FOLD = 7


def mark_layers():
    page, flap = dogear(GRID, GRID, PAGE, FOLD)
    return page, flap


def mark_svg():
    page, flap = mark_layers()
    d = rows_to_path(union(page, flap))
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="96" height="96" viewBox="0 0 {GRID} {GRID}" '
        f'shape-rendering="crispEdges" color="{INK}"><title>Bookmark</title>'
        f'<path fill="currentColor" d="{d}"/></svg>\n'
    )


# --- app icons -------------------------------------------------------------------

def tile(size, fill, edge):
    """macOS Big Sur+ icon body: 824/1024 of the canvas, continuous-ish corners."""
    k = size / 1024
    x, s, r = 100 * k, 824 * k, 185 * k
    return (
        f'<rect x="{x:g}" y="{x:g}" width="{s:g}" height="{s:g}" rx="{r:g}" fill="{fill}"/>'
        f'<rect x="{x + 0.5 * k:g}" y="{x + 0.5 * k:g}" width="{s - k:g}" height="{s - k:g}" rx="{r - 0.5 * k:g}" '
        f'fill="none" stroke="{edge}" stroke-width="{k:g}"/>'
    )


def icon_svg(size, page, flap, shadow, u, ox, oy, colors, title="Bookmark"):
    bg, ink, sh, edge = colors
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 {size} {size}">',
        f"<title>{title}</title>",
        tile(size, bg, edge),
        f'<g shape-rendering="crispEdges">',
    ]
    if shadow is not None:
        parts.append(f'<path fill="{sh}" d="{rows_to_path(shadow, ox, oy, u)}"/>')
    parts.append(f'<path fill="{ink}" d="{rows_to_path(union(page, flap), ox, oy, u)}"/>')
    parts.append("</g></svg>\n")
    return "".join(parts)


LIGHT = (PAPER, INK, SHADOW, "rgba(0,0,0,0.08)")
DARK = (NIGHT, NIGHT_PAPER, NIGHT_SHADOW, "rgba(255,255,255,0.10)")


def big_icon(colors):
    # 24-unit pixels on the 1024 canvas, the mark centred (nudged 4px left to
    # balance its shadow). Offsets divide by 8, so the 512, 256 and 128 renders
    # stay on whole pixels too.
    page, flap = mark_layers()
    sh = shadow_bits(GRID, GRID, PAGE, FOLD)
    u, ox, oy = 24, 208, 224
    return icon_svg(1024, page, flap, sh, u, ox, oy, colors)


def small_icon(size):
    """Hand-tuned masters: one icon pixel per grid cell."""
    if size == 16:
        page, flap = dogear(16, 16, (4, 3, 12, 13), 4)
        sh = None  # no room for a shadow at 16px
    else:  # 32
        page, flap = dogear(32, 32, (9, 6, 23, 26), 6)
        sh = shadow_bits(32, 32, (9, 6, 23, 26), 6)
    return icon_svg(size, page, flap, sh, 1, 0, 0, LIGHT)


# --- wordmark ----------------------------------------------------------------------

def wordmark_svg():
    """Mark + 'Bookmark' set in Geist Pixel, traced at its own pixel grid (wordmark-pixels.txt): 19 units cap height, so the 20-unit page sits just above it."""
    src = HERE / "wordmark-pixels.txt"
    if not src.exists():
        return None
    text = [r for r in src.read_text().splitlines() if r.strip(".") or r]
    th = len(text)
    page, flap = mark_layers()
    mark = union(page, flap)
    # crop the mark to its ink box
    ys = [y for y, r in enumerate(mark) if any(r)]
    xs = [x for r in mark for x, b in enumerate(r) if b]
    mark = [r[min(xs): max(xs) + 1] for r in mark[min(ys): max(ys) + 1]]
    mh, mw = len(mark), len(mark[0])
    gap = 8
    W = mw + gap + len(text[0])
    H = max(mh, th)
    ty = H - th  # sit the text on the page's bottom edge
    d = rows_to_path(mark) + rows_to_path(text, mw + gap, ty)
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{W * 4}" height="{H * 4}" viewBox="0 0 {W} {H}" '
        f'shape-rendering="crispEdges" color="{INK}"><title>Bookmark</title>'
        f'<path fill="currentColor" d="{d}"/></svg>\n'
    )


# --- site icons --------------------------------------------------------------------

def hex_rgb(c):
    return tuple(int(c[i: i + 2], 16) for i in (1, 3, 5))


def write_png(path, size, layers, bg=None, u=1, ox=0, oy=0):
    """Paint bit layers [(bits, colour)] as u×u blocks at (ox, oy) on a size×size
    canvas (transparent, or `bg`), straight to an 8-bit RGBA PNG: no resampling."""
    fill = (*hex_rgb(bg), 255) if bg else (0, 0, 0, 0)
    px = [[fill] * size for _ in range(size)]
    for bits, colour in layers:
        rgba = (*hex_rgb(colour), 255)
        for y, row in enumerate(bits):
            for x, on in enumerate(row):
                if on:
                    for yy in range(oy + y * u, oy + (y + 1) * u):
                        for xx in range(ox + x * u, ox + (x + 1) * u):
                            px[yy][xx] = rgba
    raw = b"".join(b"\0" + b"".join(bytes(c) for c in row) for row in px)
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


FAVICON = (16, (3, 1, 13, 14), 5)  # grid, page, fold: the page fills the tab icon
NAV = (14, (3, 2, 11, 12), 4)


def favicon_svg():
    n, page, fold = FAVICON
    pg, fl = dogear(n, n, page, fold)
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{n}" height="{n}" viewBox="0 0 {n} {n}" shape-rendering="crispEdges">'
        f"<style>path{{fill:{INK}}}@media (prefers-color-scheme:dark){{path{{fill:{NIGHT_PAPER}}}}}</style>"
        f'<path d="{rows_to_path(union(pg, fl))}"/></svg>\n'
    )


def nav_svg():
    n, page, fold = NAV
    pg, fl = dogear(n, n, page, fold)
    sh = shadow_bits(n, n, page, fold)
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{n * 2}" height="{n * 2}" viewBox="0 0 {n} {n}" shape-rendering="crispEdges">'
        f'<rect width="{n}" height="{n}" fill="{PAPER}"/>'
        f'<path fill="{SHADOW}" d="{rows_to_path(sh)}"/>'
        f'<path fill="{INK}" d="{rows_to_path(union(pg, fl))}"/></svg>\n'
    )


def site_icons():
    if not SITE_IMG.is_dir():
        return
    (SITE_IMG / "favicon.svg").write_text(favicon_svg())
    (SITE_IMG / "icon-nav.svg").write_text(nav_svg())
    n, page, fold = FAVICON
    pg, fl = dogear(n, n, page, fold)
    write_png(SITE_IMG / "favicon-32.png", 32, [(union(pg, fl), INK)], PAPER, u=2)
    # 180 px full bleed: the 24-grid mark at 6 px per cell, centred like the app icon.
    pg, fl = mark_layers()
    sh = shadow_bits(GRID, GRID, PAGE, FOLD)
    write_png(SITE_IMG / "apple-touch-icon.png", 180, [(sh, SHADOW), (union(pg, fl), INK)], PAPER, u=6, ox=15, oy=18)
    print("wrote site/img: favicon.svg, favicon-32.png, apple-touch-icon.png, icon-nav.svg")


def main():
    out = {
        "mark.svg": mark_svg(),
        "icon-light.svg": big_icon(LIGHT),
        "icon-dark.svg": big_icon(DARK),
        "icon-light-16.svg": small_icon(16),
        "icon-light-32.svg": small_icon(32),
        "wordmark.svg": wordmark_svg(),
    }
    for name, svg in out.items():
        if svg:
            (HERE / name).write_text(svg)
            print("wrote", name)
    site_icons()


if __name__ == "__main__":
    main()
