"""Render text in Fontin SmallCaps - the font PoE2 uses for ground labels -
from the bitmap atlases Path of Building ships (SimpleGraphic/Fonts/*.tga + .tgf).

Lets the tests check OCR against the real label font instead of Georgia.
"""
from __future__ import annotations

import os
import re
from functools import lru_cache
from pathlib import Path

import numpy as np
from PIL import Image

FONT_DIR = Path(os.environ.get("APPDATA", "")) / "Path of Building Community (PoE2)" / "SimpleGraphic" / "Fonts"
FACE = "Fontin SmallCaps"
_GLYPH = re.compile(r"GLYPH\s+(-?\d+)\s+(-?\d+)\s+(-?\d+)\s+(-?\d+)\s+(-?\d+);\s*//\s*(\d+)")


def available() -> bool:
    return (FONT_DIR / f"{FACE}.tgf").exists()


@lru_cache(maxsize=None)
def _tables() -> dict[int, dict[int, tuple[int, int, int, int, int]]]:
    tables: dict[int, dict] = {}
    cur = None
    for line in (FONT_DIR / f"{FACE}.tgf").read_text(encoding="latin-1").splitlines():
        if line.startswith("HEIGHT"):
            cur = int(re.findall(r"\d+", line)[0])
            tables[cur] = {}
            continue
        m = _GLYPH.search(line)
        if m and cur is not None:
            x, y, w, sl, sr, code = map(int, m.groups())
            tables[cur][code] = (x, y, w, sl, sr)
    return tables


@lru_cache(maxsize=None)
def _atlas(height: int) -> np.ndarray:
    img = Image.open(FONT_DIR / f"{FACE}.{height}.tga").convert("RGBA")
    a = np.array(img)
    # Glyph coverage: use alpha if present, else luminance.
    cov = a[..., 3] if a[..., 3].max() > 0 and a[..., 3].min() < 255 else a[..., :3].max(axis=2)
    return cov.astype(np.float32) / 255.0


def nearest_height(px: int) -> int:
    return min(_tables().keys(), key=lambda h: abs(h - px))


def render_mask(text: str, px: int) -> np.ndarray:
    """Return an HxW float coverage mask for `text` at roughly `px` pixels high."""
    h = nearest_height(px)
    table, atlas = _tables()[h], _atlas(h)
    pieces, width = [], 0
    for ch in text:
        g = table.get(ord(ch)) or table.get(ord("?"))
        x, y, w, sl, sr = g
        pieces.append((width + sl, atlas[y:y + h, x:x + w]))
        width += sl + w + sr
    mask = np.zeros((h, max(width, 1)), dtype=np.float32)
    for ox, glyph in pieces:
        gw = glyph.shape[1]
        mask[:, ox:ox + gw] = np.maximum(mask[:, ox:ox + gw], glyph[:, : mask.shape[1] - ox])
    return mask
