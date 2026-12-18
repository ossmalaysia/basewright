#!/usr/bin/env python3
"""Regenerate the Basewright SVGs, with optional PNGs in --preview-dir."""

import argparse
from itertools import pairwise
from math import sqrt
from pathlib import Path


TILE_SIZE = 1024
THICKNESS = 0.14
SIZES = {
    "master": (600, 0.06),
    "small": (900, 0.09),
}

SQUARE = ((0, 0), (1, 0), (1, 1), (0, 1))

# The glyph's x axis points back-right after projection. Wind the counters
# opposite the outline so their outward normals point into the holes.
B_OUTLINE = (
    (0.02, 0.02), (0.63, 0.02), (0.79, 0.07), (0.89, 0.17),
    (0.92, 0.27), (0.89, 0.37), (0.81, 0.45), (0.74, 0.49),
    (0.86, 0.54), (0.95, 0.63), (0.98, 0.73), (0.95, 0.84),
    (0.85, 0.94), (0.69, 0.98), (0.02, 0.98),
)
B_COUNTERS = (
    (
        (0.22, 0.18), (0.56, 0.18), (0.67, 0.21), (0.73, 0.26),
        (0.73, 0.31), (0.66, 0.37), (0.56, 0.39), (0.22, 0.39),
    ),
    (
        (0.22, 0.57), (0.60, 0.57), (0.72, 0.61), (0.77, 0.67),
        (0.77, 0.73), (0.72, 0.79), (0.61, 0.82), (0.22, 0.82),
    ),
)
B_FOOTPRINT = tuple(
    tuple((y, 1 - x) for x, y in loop)
    for loop in (B_OUTLINE, *(counter[::-1] for counter in B_COUNTERS))
)

# Bottom to top. Heights are in footprint units.
SLABS = ((SQUARE,), (SQUARE,), B_FOOTPRINT)

# Each palette gives the top, +v wall, and +u wall colours in that order.
ACCENT = ("#8DB4FF", "#6599FE", "#4C82EE")
VARIANTS = (
    (
        "A", (("master", "basewright-logo.svg"), ("small", "basewright-logo-small.svg")),
        'fill="#1848C4"', ("#FFFFFF", "#DCE6FF", "#B8CBFA"),
    ),
    (
        "B", (("master", "basewright-logo-white.svg"),),
        'fill="#FFFFFF" stroke="#E3E8F4" stroke-width="1"',
        ("#2A5BD9", "#1848C4", "#10348F"),
    ),
)


def isometric(u, v, z):
    return (u - v) * sqrt(3) / 2, (u + v) / 2 - z


def stack_projection(mark_width, gap):
    vertices = []
    for level, footprint in enumerate(SLABS):
        bottom = level * (THICKNESS + gap)
        vertices.extend(
            isometric(u, v, z)
            for u, v in footprint[0]
            for z in (bottom, bottom + THICKNESS)
        )

    xs, ys = zip(*vertices)
    scale = mark_width / (max(xs) - min(xs))
    mid_x = (min(xs) + max(xs)) / 2
    mid_y = (min(ys) + max(ys)) / 2

    def project(point, z):
        x, y = isometric(*point, z)
        x = TILE_SIZE / 2 + (x - mid_x) * scale
        y = TILE_SIZE / 2 + (y - mid_y) * scale
        return f"{x:.6f},{y:.6f}"

    return project


def draw_slab(footprint, bottom, palette, project):
    top = bottom + THICKNESS
    top_fill, left_fill, right_fill = palette
    walls = []
    for loop in footprint:
        for start, end in pairwise((*loop, loop[0])):
            normal_u = end[1] - start[1]
            normal_v = start[0] - end[0]
            # The viewer is on the +u/+v side. Skip back and edge-on walls.
            if normal_u + normal_v <= 1e-9:
                continue
            fill = right_fill if normal_u > normal_v else left_fill
            depth = (sum(start) + sum(end)) / 2
            points = " ".join((
                project(start, top), project(end, top),
                project(end, bottom), project(start, bottom),
            ))
            walls.append((depth, f'  <polygon points="{points}" fill="{fill}"/>'))

    for _, wall in sorted(walls, key=lambda wall: wall[0]):
        yield wall

    face = " ".join(
        "M " + " L ".join(project(point, top) for point in loop) + " Z"
        for loop in footprint
    )
    yield f'  <path d="{face}" fill="{top_fill}" fill-rule="evenodd"/>'


def draw_logo(tile, base_palette, mark_width, gap):
    project = stack_projection(mark_width, gap)
    lines = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {TILE_SIZE} {TILE_SIZE}"'
        f' width="{TILE_SIZE}" height="{TILE_SIZE}">',
        "  <title>Basewright</title>",
        f'  <rect width="{TILE_SIZE}" height="{TILE_SIZE}" rx="228" {tile}/>',
    ]
    for level, (footprint, palette) in enumerate(zip(SLABS, (base_palette, ACCENT, base_palette))):
        lines.extend(draw_slab(footprint, level * (THICKNESS + gap), palette, project))
    return "\n".join([*lines, "</svg>", ""])


def render_previews(svg, preview_name, preview_dir, include_master):
    import pymupdf
    from PIL import Image

    with pymupdf.open(svg) as document:
        page = document[0]
        scale = TILE_SIZE / page.rect.width
        pixmap = page.get_pixmap(matrix=pymupdf.Matrix(scale, scale), alpha=True)
        full_size = Image.frombytes("RGBa", (pixmap.width, pixmap.height), pixmap.samples)

    if include_master:
        full_size.convert("RGBA").save(preview_dir / f"{preview_name}-1024.png")
    for size in (32, 16):
        preview = full_size.resize((size, size), Image.Resampling.LANCZOS).convert("RGBA")
        preview.save(preview_dir / f"{preview_name}-{size}.png")
        upscale = preview.resize((size * 8, size * 8), Image.Resampling.NEAREST)
        upscale.save(preview_dir / f"{preview_name}-{size}-up.png")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--size", choices=SIZES, help="limit output to master or favicon geometry")
    parser.add_argument("--preview-dir", type=Path, help="write PNG previews with PyMuPDF and Pillow")
    args = parser.parse_args()
    if args.preview_dir is not None:
        args.preview_dir.mkdir(parents=True, exist_ok=True)

    brand_dir = Path(__file__).resolve().parent
    for variant, outputs, tile, base_palette in VARIANTS:
        for size, filename in outputs:
            if args.size is not None and size != args.size:
                continue
            mark_width, gap = SIZES[size]
            svg = brand_dir / filename
            svg.write_text(draw_logo(tile, base_palette, mark_width, gap), encoding="utf-8")
            if args.preview_dir is not None:
                is_master = size == "master"
                suffix = "" if is_master else f"-{size}"
                render_previews(svg, f"F-{variant}{suffix}", args.preview_dir, is_master)


if __name__ == "__main__":
    main()
