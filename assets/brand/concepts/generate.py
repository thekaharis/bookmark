"""Pixel-grid logo concepts for Bookmark.

Each concept is painted as tones (0..1) on a small grid, then turned into
1-bit pixels with an 8x8 ordered (Bayer) dither and written out as a single
crisp SVG path. Run:  python3 generate.py   (writes SVGs + index.html here)
"""

from pathlib import Path

HERE = Path(__file__).parent
INK = "#161616"

B8 = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
]


def inside(poly, x, y):
    """Even-odd test of a point against a polygon [(x, y), ...]."""
    c = False
    n = len(poly)
    for i in range(n):
        x1, y1 = poly[i]
        x2, y2 = poly[(i + 1) % n]
        if (y1 > y) != (y2 > y) and x < (x2 - x1) * (y - y1) / (y2 - y1) + x1:
            c = not c
    return c


class Grid:
    def __init__(self, w, h):
        self.w, self.h = w, h
        self.t = [[0.0] * w for _ in range(h)]

    def cells(self, poly):
        return {(x, y) for y in range(self.h) for x in range(self.w) if inside(poly, x + 0.5, y + 0.5)}

    def fill(self, cells, tone):
        for x, y in cells:
            if 0 <= x < self.w and 0 <= y < self.h:
                self.t[y][x] = tone(x, y) if callable(tone) else tone

    def poly(self, poly, tone=1.0):
        self.fill(self.cells(poly), tone)

    def outline(self, poly, tone=1.0):
        c = self.cells(poly)
        edge = {(x, y) for x, y in c if any((x + dx, y + dy) not in c for dx, dy in ((1, 0), (-1, 0), (0, 1), (0, -1)))}
        self.fill(edge, tone)

    def gap(self, poly, r=1):
        """Clear `poly` grown by r pixels (8-neighbourhood): a knock-out gap."""
        c = self.cells(poly)
        grown = {(x + dx, y + dy) for x, y in c for dx in range(-r, r + 1) for dy in range(-r, r + 1)}
        self.fill(grown, 0.0)

    def bits(self):
        return [[self.t[y][x] * 64 > B8[y % 8][x % 8] + 0.5 for x in range(self.w)] for y in range(self.h)]

    def path(self):
        d = []
        for y, row in enumerate(self.bits()):
            x = 0
            while x < self.w:
                if row[x]:
                    s = x
                    while x < self.w and row[x]:
                        x += 1
                    d.append(f"M{s} {y}h{x - s}v1h-{x - s}z")
                else:
                    x += 1
        return "".join(d)

    def svg(self, title, scale=8):
        return (
            f'<svg xmlns="http://www.w3.org/2000/svg" width="{self.w * scale}" height="{self.h * scale}" '
            f'viewBox="0 0 {self.w} {self.h}" shape-rendering="crispEdges" color="{INK}">'
            f"<title>{title}</title>"
            f'<path fill="currentColor" d="{self.path()}"/></svg>\n'
        )


def ribbon(x0, x1, y0, y1, notch):
    """Ribbon spanning columns x0..x1-1 and rows y0..y1-1, V-notch `notch` deep."""
    return [(x0, y0), (x1, y0), (x1, y1), ((x0 + x1) / 2, y1 - notch), (x0, y1)]


def rect(x0, y0, x1, y1):
    return [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]


# --- concepts ---------------------------------------------------------------

def c1_ribbon():
    """The plain ribbon, with a dithered drop shadow."""
    g = Grid(24, 24)
    r = ribbon(7, 16, 3, 20, 4)
    g.poly([(x + 2, y + 2) for x, y in r], 0.5)
    g.poly(r)
    return g


def c2_page():
    """A page in a light dither with a solid edge; the ribbon breaks its top."""
    g = Grid(24, 24)
    page = rect(4, 4, 20, 23)
    g.poly(page, 0.5)
    g.outline(page)
    r = ribbon(12, 17, 1, 14, 3)
    g.gap(r)
    g.poly(r)
    return g


def c3_dissolve():
    """A ribbon that dithers away towards its tail."""
    g = Grid(24, 24)
    bands = [0.25, 0.5, 0.75]  # 4-row bands from the top, then solid
    g.poly(ribbon(6, 18, 1, 23, 5), lambda x, y: bands[(y - 1) // 4] if y < 13 else 1.0)
    return g


def c4_dogear():
    """The original bookmark: a dog-eared page. The fold is the dither."""
    g = Grid(24, 24)
    g.poly([(5, 2), (13, 2), (20, 9), (20, 22), (5, 22)])
    flap = [(13, 2), (20, 9), (13, 9)]
    g.gap(flap)
    g.poly([(13, 2), (20, 9), (13, 9)], 0.5)
    return g


def c5_stack():
    """Three pages fanned out (merge / split), the front one carrying the ribbon."""
    g = Grid(24, 24)
    w, h = 13, 15
    pages = [((9, 1), 0.25), ((6, 4), 0.5), ((3, 7), 1.0)]
    for (x, y), tone in pages:
        r = rect(x, y, x + w, y + h)
        g.gap(r)
        g.poly(r, tone)
    fx, fy = pages[-1][0]
    g.poly(ribbon(fx + 7, fx + 11, fy, fy + 9, 2), 0.0)
    return g


def c6_monogram():
    """A lowercase b whose stem runs on below the bowl as a ribbon tail."""
    g = Grid(24, 24)
    g.poly(ribbon(4, 11, 1, 24, 3))  # stem + tail
    g.poly([(4, 7), (17, 7), (20, 10), (20, 15), (17, 18), (4, 18)])  # bowl, cut corners
    g.poly(rect(11, 10, 16, 15), 0.5)  # counter, dithered
    return g


def c7_book():
    """An open book with dithered pages; the spine runs on as a ribbon."""
    g = Grid(24, 24)
    left = [(1, 5), (6, 4), (11, 6), (11, 18), (6, 16), (1, 17)]
    right = [(13, 6), (18, 4), (23, 5), (23, 17), (18, 16), (13, 18)]
    for p in (left, right):
        g.poly(p, 0.5)
        g.outline(p)
    g.poly(ribbon(10, 14, 5, 23, 1.5))
    return g


CONCEPTS = [
    ("ribbon", "Ribbon", c1_ribbon, "The bare ribbon, lifted off the page by a checkerboard shadow. The most legible at 16px."),
    ("page", "Page", c2_page, "A light-dithered sheet with a hard edge; the ribbon breaks through its top. Closest to the current icon."),
    ("dissolve", "Dissolve", c3_dissolve, "A ribbon that resolves out of the dither in hard 4-row steps; the notch stays crisp. The dither is the logo."),
    ("dogear", "Dog-ear", c4_dogear, "The oldest bookmark there is: a folded corner. The fold is a 50% dither."),
    ("stack", "Stack", c5_stack, "Three pages fanned in three tones (merge, split, tabs); the ribbon is cut out of the front one."),
    ("monogram", "Monogram", c6_monogram, "A pixel lowercase b whose stem runs on as a ribbon tail. Counter is dithered."),
    ("book", "Open book", c7_book, "Two dithered pages and a ribbon hanging from the spine. The most literal, and the busiest."),
]


def main():
    cards = []
    for i, (slug, name, fn, blurb) in enumerate(CONCEPTS, 1):
        g = fn()
        svg = g.svg(f"Bookmark - {name}")
        (HERE / f"{i}-{slug}.svg").write_text(svg)
        inline = lambda s: g.svg(name, s).replace(f' color="{INK}"', "")
        cards.append(f"""
  <article>
    <div class="tiles">
      <div class="tile light">{inline(8)}</div>
      <div class="tile dark">{inline(8)}</div>
    </div>
    <div class="sizes">
      <span class="light">{inline(1)}{inline(2)}{inline(4)}</span>
      <span class="dark">{inline(1)}{inline(2)}{inline(4)}</span>
    </div>
    <div class="lockup">{inline(2)}<span>Bookmark</span></div>
    <h2>{i:02d} &nbsp;{name}</h2>
    <p>{blurb}</p>
    <code>{i}-{slug}.svg</code>
  </article>""")

    import base64
    FONT = base64.b64encode((HERE / "../../../site/fonts/GeistPixel-Square.woff2").read_bytes()).decode()
    html = f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Logo concepts</title>
<style>
@font-face {{ font-family: "Geist Pixel"; src: url("data:font/woff2;base64,{FONT}") format("woff2"); }}
:root {{ --bg: #fafafa; --white: #fff; --line: #e2e2e0; --ink: {INK}; --muted: #7a7a77; --night: #131314; --night-ink: #e8e8e6; }}
* {{ box-sizing: border-box; }}
body {{ margin: 0; background: var(--bg); color: var(--ink); font: 14px/1.5 ui-monospace, "SF Mono", Menlo, monospace; }}
header, main {{ max-width: 1180px; margin: 0 auto; padding: 0 16px; }}
header {{ padding-top: 40px; padding-bottom: 8px; }}
h1 {{ font: 400 34px "Geist Pixel", monospace; margin: 0 0 6px; }}
header p {{ color: var(--muted); margin: 0; }}
main {{ display: grid; grid-template-columns: repeat(auto-fill, minmax(340px, 1fr)); gap: 16px; padding-top: 24px; padding-bottom: 48px; }}
article {{ background: var(--white); border: 1px solid var(--line); border-radius: 12px; padding: 14px; }}
.tiles {{ display: grid; grid-template-columns: 1fr 1fr; gap: 8px; }}
.tile {{ display: grid; place-items: center; aspect-ratio: 1; border-radius: 8px; }}
.tile svg {{ width: 100%; height: auto; max-width: 192px; }}
.light {{ background: var(--bg); color: var(--ink); }}
.dark {{ background: var(--night); color: var(--night-ink); }}
svg {{ color: inherit; display: block; }}
.sizes {{ display: grid; grid-template-columns: 1fr 1fr; gap: 8px; margin-top: 8px; }}
.sizes span {{ display: flex; align-items: flex-end; gap: 14px; padding: 12px; border-radius: 8px; }}
.lockup {{ display: flex; align-items: center; gap: 10px; margin: 14px 2px 0; }}
.lockup span {{ font: 400 36px/1 "Geist Pixel", monospace; letter-spacing: -0.5px; }}
h2 {{ font: 400 18px "Geist Pixel", monospace; margin: 14px 2px 2px; }}
p {{ margin: 0 2px 8px; color: var(--muted); }}
code {{ font-size: 12px; color: var(--muted); margin-left: 2px; }}
</style></head>
<body>
<header>
  <h1>Bookmark &middot; logo concepts</h1>
  <p>24&times;24 pixel grids, one ink, 8&times;8 ordered dither. Shown at 8&times;, then 1&times; / 2&times; / 4&times;, then beside the wordmark.</p>
</header>
<main>{"".join(cards)}
</main>
</body></html>
"""
    (HERE / "index.html").write_text(html)
    print("wrote", len(CONCEPTS), "concepts")


if __name__ == "__main__":
    main()
