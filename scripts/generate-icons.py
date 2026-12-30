#!/usr/bin/env python3
"""Generate all desktop icon assets from icons/icon.png.

Requires Pillow (development-time only). The generated files are committed so
normal builds do not need Python imaging dependencies.
"""

from __future__ import annotations

from pathlib import Path

from PIL import Image, ImageChops, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
ICONS = ROOT / "crates" / "skein-gui" / "icons"
SOURCE = ICONS / "icon.png"
PNG_TARGETS = {
    "32x32.png": 32,
    "128x128.png": 128,
    "128x128@2x.png": 256,
}
ICO_SIZES = (16, 24, 32, 48, 64, 128, 256)
CORNER_RADIUS_RATIO = 0.20


def load_source() -> tuple[Image.Image, bool]:
    with Image.open(SOURCE) as opened:
        if opened.width != opened.height:
            raise ValueError(f"{SOURCE.name} must be square, got {opened.size}")
        return opened.convert("RGBA"), "A" in opened.getbands()


def rounded_mask(size: int) -> Image.Image:
    mask_scale = 4
    mask_size = size * mask_scale
    mask = Image.new("L", (mask_size, mask_size), 0)
    draw = ImageDraw.Draw(mask)
    draw.rounded_rectangle(
        (0, 0, mask_size - 1, mask_size - 1),
        radius=round(mask_size * CORNER_RADIUS_RATIO),
        fill=255,
    )
    # BOX area filtering antialiases the mask without ringing into the corners.
    return mask.resize((size, size), Image.Resampling.BOX)


def render_icon(source: Image.Image, has_alpha: bool, size: int) -> Image.Image:
    if source.size == (size, size):
        rendered = source.copy()
    else:
        rendered = source.resize((size, size), Image.Resampling.LANCZOS)
    # Mask each output size independently so corners stay fully transparent
    # instead of picking up a faint alpha fringe from downsampling the 1024px mask.
    mask = rounded_mask(size)
    alpha = ImageChops.multiply(rendered.getchannel("A"), mask) if has_alpha else mask
    rendered.putalpha(alpha)
    return rendered


def main() -> None:
    source, has_alpha = load_source()
    frames: dict[int, Image.Image] = {}

    def frame(size: int) -> Image.Image:
        if size not in frames:
            frames[size] = render_icon(source, has_alpha, size)
        return frames[size]

    for filename, size in PNG_TARGETS.items():
        frame(size).save(ICONS / filename, format="PNG", optimize=True)

    ico_frames = [frame(size) for size in ICO_SIZES]
    ico_frames[-1].save(
        ICONS / "icon.ico",
        format="ICO",
        sizes=[(size, size) for size in ICO_SIZES],
        append_images=ico_frames[:-1],
    )

    png_summary = ", ".join(
        f"{filename} ({size}x{size})" for filename, size in PNG_TARGETS.items()
    )
    ico_summary = "/".join(str(size) for size in ICO_SIZES)
    print(
        f"generated from {SOURCE.name}: {png_summary}, "
        f"icon.ico ({ico_summary})"
    )


if __name__ == "__main__":
    main()
