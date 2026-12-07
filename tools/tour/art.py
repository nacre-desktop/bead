#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Procedural art for the tour: four 2560x1440 wallpapers and the now-playing album art.

python3 tools/tour/art.py OUT_DIR   (needs Pillow) writes topo.jpg, bauhaus.png, synthwave.jpg, pastel.jpg and
album.jpg. Every image is drawn from fixed seeds: no photo or third-party image is used.
"""
import math
import random
import sys
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter

W, H = 2560, 1440


def lerp(a, b, t):
    return tuple(round(x + (y - x) * t) for x, y in zip(a, b))


def vertical(size, stops):
    """A vertical gradient through (offset, colour) stops."""
    w, h = size
    strip = Image.new("RGB", (1, h))
    for y in range(h):
        t = y / (h - 1)
        for (t0, c0), (t1, c1) in zip(stops, stops[1:]):
            if t0 <= t <= t1:
                strip.putpixel((0, y), lerp(c0, c1, (t - t0) / (t1 - t0)))
                break
    return strip.resize(size)


def topo(out):
    """Contour lines of a smooth seeded height field, on near-black green: the terminal bar's backdrop."""
    rng = random.Random(11)
    gw, gh = 320, 180
    bumps = [(rng.uniform(-.1, 1.1), rng.uniform(-.1, 1.1), rng.uniform(.08, .28), rng.uniform(-1, 1)) for _ in range(14)]
    field = Image.new("F", (gw, gh))
    field.putdata([sum(a * math.exp(-((x / gw - cx) ** 2 * 3.1 + (y / gh - cy) ** 2) / (2 * r * r)) for cx, cy, r, a in bumps)
                   for y in range(gh) for x in range(gw)])
    field = field.resize((W, H), Image.BICUBIC)
    lo, hi = field.getextrema()
    bands = field.point(lambda v: (v - lo) / (hi - lo) * 34).convert("L")
    lines = bands.filter(ImageFilter.FIND_EDGES).point(lambda v: 255 if v else 0)
    major = bands.point(lambda v: 255 if v % 5 == 0 else 0).filter(ImageFilter.FIND_EDGES).point(lambda v: 255 if v else 0)
    base = vertical((W, H), [(0, (6, 14, 11)), (1, (9, 22, 17))])
    glow = Image.new("RGB", (W, H), (0, 0, 0))
    ImageDraw.Draw(glow).ellipse((1500, -500, 3300, 1100), fill=(18, 64, 44))
    base = ImageChops.add(base, glow.filter(ImageFilter.GaussianBlur(260)))
    base.paste((34, 104, 74), mask=lines.point(lambda v: v * 46 // 100))
    base.paste((70, 196, 132), mask=major.filter(ImageFilter.MaxFilter(3)).point(lambda v: v * 30 // 100))
    base.save(out / "topo.jpg", quality=88, optimize=True)


def bauhaus(out):
    """A seeded grid of flat circles, halves, quarters and blocks in four inks on cream: the launcher's backdrop."""
    rng = random.Random(5)
    s = 2  # drawn at 2x and scaled down for clean edges
    inks = [(232, 74, 48), (245, 190, 30), (38, 76, 196), (24, 24, 36), (238, 230, 214)]
    img = Image.new("RGB", (W * s, H * s), (238, 230, 214))
    c = 320 * s
    for gy in range(H * s // c + 1):
        for gx in range(W * s // c):
            # Each cell is drawn on its own tile, so shapes that spill past it are clipped to the grid.
            bg, fg = rng.sample(inks, 2)
            tile = Image.new("RGB", (c, c), bg)
            d = ImageDraw.Draw(tile)
            kind = rng.randrange(6)
            if kind == 0:
                d.ellipse((c * .1, c * .1, c * .9, c * .9), fill=fg)
            elif kind == 1:
                start = rng.choice((0, 90, 180, 270))
                d.pieslice((0, 0, c, c), start, start + 180, fill=fg)
            elif kind == 2:
                x, y = rng.choice(((0, 0), (c, 0), (0, c), (c, c)))
                d.ellipse((x - c, y - c, x + c, y + c), fill=fg)
            elif kind == 3:
                d.rectangle((0, c / 2, c, c), fill=fg)
            elif kind == 4:
                d.polygon(rng.choice(([(0, 0), (c, 0), (0, c)], [(c, 0), (c, c), (0, c)])), fill=fg)
            else:
                r = c * .22
                for i in range(2):
                    for j in range(2):
                        x, y = c * (.28 + .44 * i), c * (.28 + .44 * j)
                        d.ellipse((x - r, y - r, x + r, y + r), fill=fg)
            img.paste(tile, (gx * c, gy * c - 80 * s))
    img.resize((W, H), Image.LANCZOS).save(out / "bauhaus.png", optimize=True)


def synthwave(out):
    """Retro sun, ridge line and a glowing perspective grid: the now-playing backdrop."""
    rng = random.Random(3)
    horizon = int(H * .62)
    img = vertical((W, H), [(0, (10, 2, 33)), (.42, (52, 8, 84)), (.62, (196, 32, 120)), (.621, (16, 3, 38)), (1, (8, 1, 22))])
    d = ImageDraw.Draw(img)
    for _ in range(260):
        x, y, r = rng.uniform(0, W), rng.uniform(0, horizon * .7), rng.choice((1, 1, 1.5, 2))
        c = rng.randint(120, 230)
        d.ellipse((x - r, y - r, x + r, y + r), fill=(c, c, min(255, c + 25)))
    # The sun: a yellow-to-pink disc with widening gaps in its lower half.
    R, cx, cy = 330, W // 2, horizon - 230
    sun = vertical((2 * R, 2 * R), [(0, (255, 214, 90)), (.55, (255, 96, 120)), (1, (220, 40, 140))])
    mask = Image.new("L", (2 * R, 2 * R), 0)
    md = ImageDraw.Draw(mask)
    md.ellipse((0, 0, 2 * R - 1, 2 * R - 1), fill=255)
    md.rectangle((0, horizon - (cy - R), 2 * R, 2 * R), fill=0)
    y, gap = R - 40, 5
    while y < 2 * R:
        md.rectangle((0, y, 2 * R, y + gap), fill=0)
        y += 30
        gap += 3
    halo = Image.new("RGB", (W, H))
    ImageDraw.Draw(halo).ellipse((cx - R - 60, cy - R - 60, cx + R + 60, cy + R + 60), fill=(150, 30, 110))
    img = ImageChops.add(img, halo.filter(ImageFilter.GaussianBlur(120)))
    img.paste(sun, (cx - R, cy - R), mask)
    # Ridge line in front of the sun.
    pts, x, h = [(0, horizon)], 0, 120.
    while x <= W:
        pts.append((x, horizon - max(10, h)))
        x += rng.uniform(40, 120)
        h = max(20, min(300, h + rng.uniform(-110, 110) * (1.6 if abs(x - cx) > 520 else .45)))
    pts += [(W, horizon)]
    ImageDraw.Draw(img).polygon(pts, fill=(28, 6, 52))
    # Grid: lines into one vanishing point, rows closer together toward the horizon, drawn twice (blurred glow + core).
    grid = Image.new("RGB", (W, H))
    g = ImageDraw.Draw(grid)
    for i in range(-26, 27):
        g.line((cx + i * 22, horizon, cx + i * 260, H), fill=(255, 60, 200), width=3)
    for k in range(1, 22):
        y = horizon + (H - horizon) * (k / 21) ** 2.2
        g.line((0, y, W, y), fill=(255, 60, 200), width=3)
    ground = Image.new("L", (W, H), 0)
    ImageDraw.Draw(ground).rectangle((0, horizon + 1, W, H), fill=255)
    glow = ImageChops.add(grid.filter(ImageFilter.GaussianBlur(9)), grid.filter(ImageFilter.GaussianBlur(3)))
    img.paste(ImageChops.add(img, ImageChops.add(glow, grid)), (0, 0), ground)
    img.save(out / "synthwave.jpg", quality=88, optimize=True)


def pastel(out):
    """Soft blurred colour fields on a pale ground: the light control centre's backdrop."""
    rng = random.Random(9)
    s = 8
    small = vertical((W // s, H // s), [(0, (246, 240, 252)), (1, (252, 244, 238))])
    d = ImageDraw.Draw(small)
    for colour in [(204, 186, 255), (255, 196, 176), (178, 232, 214), (255, 232, 164), (190, 214, 255), (250, 190, 220)]:
        for _ in range(2):
            r = rng.uniform(.12, .22) * W / s
            x, y = rng.uniform(0, W / s), rng.uniform(0, H / s)
            d.ellipse((x - r, y - r, x + r, y + r), fill=colour)
    small = small.filter(ImageFilter.GaussianBlur(26))
    small.resize((W, H), Image.BICUBIC).save(out / "pastel.jpg", quality=90, optimize=True)


def album(out):
    """Neon rings on violet, 512 px: the now-playing card's album art."""
    n = 512
    s = 2
    img = vertical((n * s, n * s), [(0, (30, 6, 60)), (1, (12, 2, 30))])
    rings = Image.new("RGB", img.size)
    d = ImageDraw.Draw(rings)
    cx, cy = n * s * .58, n * s * .62
    for i, r in enumerate(range(40 * s, 460 * s, 34 * s)):
        colour = (0, 230, 255) if i % 2 else (255, 50, 190)
        d.ellipse((cx - r, cy - r, cx + r, cy + r), outline=colour, width=5 * s)
    img = ImageChops.add(img, ImageChops.add(rings.filter(ImageFilter.GaussianBlur(14 * s)), rings))
    d = ImageDraw.Draw(img)
    d.ellipse((cx - 22 * s, cy - 22 * s, cx + 22 * s, cy + 22 * s), fill=(255, 220, 120))
    img.resize((400, 400), Image.LANCZOS).save(out / "album.jpg", quality=90, optimize=True)


if __name__ == "__main__":
    target = Path(sys.argv[1] if len(sys.argv) > 1 else ".")
    target.mkdir(parents=True, exist_ok=True)
    for make in (topo, bauhaus, synthwave, pastel, album):
        make(target)
