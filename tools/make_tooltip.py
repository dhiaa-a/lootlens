"""Render a PoE2-like tooltip of a rare item in the game's own font, to test reading it with real OCR.

    python tools/make_tooltip.py OUT.png
"""
import sys

import numpy as np
from PIL import Image

import fontin

YELLOW, GREY, BLUE, WHITE = (255, 255, 119), (127, 127, 127), (136, 136, 255), (255, 255, 255)
BOOTS = [("Skull Road", YELLOW, 30), ("Monument Greaves", YELLOW, 30), ("Boots", GREY, 22), ("Quality: +10%", GREY, 22), ("Armour: 412", GREY, 22), ("Requires: Level 54, 50 Str", GREY, 22),
         ("Item Level: 78", GREY, 22), ("30% increased Movement Speed", BLUE, 22), ("45% increased Armour", BLUE, 22), ("+139 to maximum Life", BLUE, 22), ("+30% to Fire Resistance", BLUE, 22),
         ("+17% to Chaos Resistance", BLUE, 22), ("12% increased Rarity of Items found", BLUE, 22)]
RING = [("Gale Loop", YELLOW, 30), ("Sapphire Ring", YELLOW, 30), ("Ring", GREY, 22), ("Requires: Level 40", GREY, 22), ("Item Level: 81", GREY, 22), ("+25% to Cold Resistance", BLUE, 22),
        ("Adds 8 to 15 Physical Damage to Attacks", BLUE, 22), ("32% increased Lightning Damage", BLUE, 22), ("+15% to all Elemental Resistances", BLUE, 22), ("+102 to maximum Life", BLUE, 22),
        ("+43% to Lightning Resistance", BLUE, 22)]


def draw(img, lines, cx, y):
    w = max(fontin.render_mask(t, px).shape[1] for t, _, px in lines) + 60
    h = sum(int(px * 1.35) for _, _, px in lines) + 30
    img[y:y + h, cx - w // 2:cx + w // 2] *= 0.08
    y += 12
    for t, c, px in lines:
        m = fontin.render_mask(t, px).astype(np.float32)
        m = m / max(m.max(), 1)
        x = cx - m.shape[1] // 2
        box = img[y:y + m.shape[0], x:x + m.shape[1]]
        box[:] = box * (1 - m[..., None]) + np.array(c, np.float32) * m[..., None]
        y += int(px * 1.35)


rng = np.random.default_rng(3)
noise = np.asarray(Image.fromarray(rng.integers(20, 90, (90, 160, 3), dtype=np.uint8)).resize((2560, 1440), Image.BICUBIC), np.float32).copy()
draw(noise, BOOTS, 700, 250)
draw(noise, RING, 1800, 500)
Image.fromarray(noise.clip(0, 255).astype(np.uint8)).save(sys.argv[1])
