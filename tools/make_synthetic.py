"""Render a synthetic PoE2-like 2560x1440 frame with ground loot labels.

Styles mirror NeverSink's PoE2 filter (solid coloured label boxes) and the
default game style (light text on translucent black). Used by tests and by
`python -m lootlens --replay` to exercise the full pipeline without the game.
"""
from __future__ import annotations

import random
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter, ImageFont

# (text, font_px, text_rgb, border_rgb, bg_rgba)
STYLES = {
    "s_tier": (45, (255, 0, 0), (255, 0, 0), (255, 255, 255, 255)),
    "a_tier": (45, (255, 255, 255), (255, 255, 255), (220, 0, 0, 255)),
    "c_tier": (42, (0, 0, 0), (0, 0, 0), (245, 139, 87, 255)),
    "d_tier": (40, (0, 0, 0), (0, 0, 0), (210, 178, 135, 255)),
    "default": (32, (170, 158, 130), None, (0, 0, 0, 190)),
    "magic": (32, (136, 136, 255), None, (0, 0, 0, 190)),
}

DEFAULT_LABELS = [
    ("Divine Orb", "s_tier", (1180, 520)),
    ("Exalted Orb", "c_tier", (760, 640)),
    ("3x Chaos Orb", "a_tier", (1500, 760)),
    ("Orb of Alchemy", "d_tier", (900, 860)),
    ("Regal Orb", "default", (1650, 480)),
    ("Orb of Annulment", "a_tier", (600, 420)),
    ("2,481 Gold", "default", (1320, 980)),
    ("Essence of Electricity", "d_tier", (1900, 640)),
    ("Sapphire Ring", "magic", (420, 980)),
]


def _font(px: int) -> ImageFont.FreeTypeFont:
    for name in ("georgia.ttf", "times.ttf", "arial.ttf"):
        try:
            return ImageFont.truetype(name, px)
        except OSError:
            continue
    return ImageFont.load_default()


def _draw_fontin(img: Image.Image, text, px, fg, border, bg, center) -> None:
    import numpy as np

    import fontin
    mask = fontin.render_mask(text, px)
    th, tw = mask.shape
    pad_x, pad_y = int(th * 0.45), int(th * 0.25)
    bw, bh = tw + 2 * pad_x, th + 2 * pad_y
    x0, y0 = center[0] - bw // 2, center[1] - bh // 2
    arr = np.array(img).astype(np.float32)
    box = arr[y0:y0 + bh, x0:x0 + bw]
    a = bg[3] / 255.0
    box[..., :3] = box[..., :3] * (1 - a) + np.array(bg[:3], dtype=np.float32) * a
    if border:
        box[:2, :, :3] = box[-2:, :, :3] = border
        box[:, :2, :3] = box[:, -2:, :3] = border
    region = box[pad_y:pad_y + th, pad_x:pad_x + tw, :3]
    m = mask[..., None]
    region[:] = region * (1 - m) + np.array(fg, dtype=np.float32) * m
    img.paste(Image.fromarray(arr.clip(0, 255).astype("uint8"), img.mode))


def render(labels=DEFAULT_LABELS, size=(2560, 1440), seed=7, ui_scale=1.0, font="georgia") -> Image.Image:
    rnd = random.Random(seed)
    w, h = size
    img = Image.new("RGB", size, (28, 22, 18))
    d = ImageDraw.Draw(img)
    # Dark, noisy "ground" texture so OCR doesn't get a clean page.
    for _ in range(9000):
        x, y = rnd.randrange(w), rnd.randrange(h)
        c = rnd.randrange(15, 75)
        r = rnd.randrange(2, 14)
        d.ellipse((x, y, x + r, y + r), fill=(c + 10, c, c - 8 if c > 8 else 0))
    img = img.filter(ImageFilter.GaussianBlur(1.2))
    if font == "fontin":
        img = img.convert("RGBA")
        for text, style, (x, y) in labels:
            px, fg, border, bg = STYLES[style]
            _draw_fontin(img, text, int(px * ui_scale * 0.62), fg, border, bg, (x, y))
        return img
    overlay = Image.new("RGBA", size, (0, 0, 0, 0))
    od = ImageDraw.Draw(overlay)
    for text, style, (x, y) in labels:
        px, fg, border, bg = STYLES[style]
        px = int(px * ui_scale * 0.62)  # filter font sizes are not pixels; ~0.62 px/unit at 1440p
        font = _font(px)
        tb = od.textbbox((0, 0), text, font=font)
        tw, th = tb[2] - tb[0], tb[3] - tb[1]
        pad_x, pad_y = int(px * 0.45), int(px * 0.3)
        box = (x - tw // 2 - pad_x, y - th // 2 - pad_y, x + tw // 2 + pad_x, y + th // 2 + pad_y)
        od.rectangle(box, fill=bg, outline=(*border, 255) if border else None, width=2)
        od.text((x - tw // 2 - tb[0], y - th // 2 - tb[1]), text, font=font, fill=(*fg, 255))
    img = Image.alpha_composite(img.convert("RGBA"), overlay)
    return img


if __name__ == "__main__":
    out = Path(sys.argv[1] if len(sys.argv) > 1 else "synthetic_frame.png")
    render().save(out)
    print(out.resolve())
