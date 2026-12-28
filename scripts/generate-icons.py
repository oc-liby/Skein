#!/usr/bin/env python3
"""Generate derived Tauri icon sizes from the 128px source icon.

Requires Pillow (development-time only). The generated files are committed so
normal builds do not need Python imaging dependencies.
"""

from pathlib import Path

from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
ICONS = ROOT / "crates" / "skein-gui" / "icons"


def main() -> None:
    source = Image.open(ICONS / "128x128.png").convert("RGBA")
    large = source.resize((256, 256), Image.Resampling.LANCZOS)
    large.save(ICONS / "128x128@2x.png")
    large.save(ICONS / "icon.icns", format="ICNS")
    print("generated 128x128@2x.png and icon.icns from 128x128.png")


if __name__ == "__main__":
    main()
