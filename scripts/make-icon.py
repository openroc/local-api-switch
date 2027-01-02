"""Draw the local-api-switch icon.

The mark: a dark rounded badge with a luminous gradient rim and a white
double arrow (the "switch upstream" gesture).  It stays readable at 16 px,
which is what the Windows tray really needs.

Outputs (into ../assets):
    icon.png      256 px, the preview / master raster
    icon-32.png    32 px, embedded in the binary for the tray icon
    icon.ico      16/24/32/48/64/128/256, embedded in the executable

Run:  python scripts/make-icon.py
"""
from __future__ import annotations

import os
from PIL import Image, ImageChops, ImageDraw, ImageFilter

S = 1024  # supersampled canvas
ASSETS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "assets")

ACCENT_A = (34, 211, 238)   # cyan-400
ACCENT_B = (129, 140, 248)  # indigo-400
DARK_A = (27, 35, 51)
DARK_B = (10, 15, 26)
WHITE = (255, 255, 255)


def lerp(a, b, t):
    return tuple(round(a[i] + (b[i] - a[i]) * t) for i in range(3))


def diagonal_gradient(size, a, b):
    """A smooth diagonal gradient from the top left to the bottom right."""
    img = Image.new("RGB", (size, size))
    px = img.load()
    for y in range(size):
        for x in range(size):
            t = (x + y) / (2 * (size - 1))
            px[x, y] = lerp(a, b, t)
    return img


def rounded_mask(size, box, radius):
    m = Image.new("L", (size, size), 0)
    ImageDraw.Draw(m).rounded_rectangle(box, radius=radius, fill=255)
    return m


def arrow_mask(shaft_y, head_x, tail_x, direction, thickness=94, head_half=96):
    """One arrow: a rounded shaft plus a triangular head, pointing right (+)
    or left (-).  `head_x` is the x of the head tip, `tail_x` the x of the
    rounded tail."""
    m = Image.new("L", (S, S), 0)
    d = ImageDraw.Draw(m)
    if direction > 0:  # pointing right
        base = head_x - 132
        d.rectangle([tail_x, shaft_y - thickness // 2, base, shaft_y + thickness // 2], fill=255)
        d.ellipse([tail_x, shaft_y - thickness // 2, tail_x + thickness, shaft_y + thickness // 2], fill=255)
        d.polygon(
            [(base + thickness // 2, shaft_y - head_half), (head_x, shaft_y), (base + thickness // 2, shaft_y + head_half)],
            fill=255,
        )
    else:  # pointing left
        base = head_x + 132
        d.rectangle([base, shaft_y - thickness // 2, tail_x, shaft_y + thickness // 2], fill=255)
        d.ellipse([tail_x - thickness, shaft_y - thickness // 2, tail_x, shaft_y + thickness // 2], fill=255)
        d.polygon(
            [(base - thickness // 2, shaft_y - head_half), (head_x, shaft_y), (base - thickness // 2, shaft_y + head_half)],
            fill=255,
        )
    return m


def build_master():
    canvas = Image.new("RGBA", (S, S), (0, 0, 0, 0))

    # 1. the badge: a gradient rim with a dark interior
    accent = diagonal_gradient(S, ACCENT_A, ACCENT_B).convert("RGBA")
    rim = rounded_mask(S, (64, 64, S - 64, S - 64), 232)
    canvas.paste(accent, (0, 0), rim)

    dark = diagonal_gradient(S, DARK_A, DARK_B).convert("RGBA")
    inner = rounded_mask(S, (116, 116, S - 116, S - 116), 194)
    canvas.paste(dark, (0, 0), inner)

    # 2. the two arrows
    arrows = ImageChops.lighter(
        arrow_mask(shaft_y=428, head_x=800, tail_x=330, direction=1),
        arrow_mask(shaft_y=596, head_x=224, tail_x=694, direction=-1),
    )

    # 3. a soft accent glow behind the arrows
    glow = arrows.filter(ImageFilter.GaussianBlur(30)).point(lambda v: int(v * 0.55))
    canvas.paste(Image.new("RGBA", (S, S), ACCENT_A + (255,)), (0, 0), glow)

    # 4. the arrows on top
    canvas.paste(Image.new("RGBA", (S, S), WHITE + (255,)), (0, 0), arrows)

    return canvas


def main():
    os.makedirs(ASSETS, exist_ok=True)
    master = build_master()

    master.resize((256, 256), Image.LANCZOS).save(os.path.join(ASSETS, "icon.png"))
    master.resize((32, 32), Image.LANCZOS).save(os.path.join(ASSETS, "icon-32.png"))
    master.save(
        os.path.join(ASSETS, "icon.ico"),
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )
    print("wrote assets/icon.png, assets/icon-32.png, assets/icon.ico")


if __name__ == "__main__":
    main()
