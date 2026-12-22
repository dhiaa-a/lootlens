"""A fake 'game' window for testing the live pipeline without PoE2 running.

Draws PoE2-style ground labels (NeverSink-like coloured boxes and default
dark labels) on a noisy dark ground, drops a new item every ~1.2 s and pans
the camera, so capture, OCR, matching, tracking and the overlay all run for real.
"""
from __future__ import annotations

import math
import time

import numpy as np
from PySide6.QtCore import QRectF, Qt, QTimer
from PySide6.QtGui import QColor, QFont, QFontMetrics, QImage, QPainter, QPen, QPixmap
from PySide6.QtWidgets import QWidget

DEMO_TITLE = "LootLens Demo (fake PoE2)"

STYLES = {  # font px, text, border, background
    "s": (30, QColor(255, 0, 0), QColor(255, 0, 0), QColor(255, 255, 255)),
    "a": (30, QColor(255, 255, 255), QColor(255, 255, 255), QColor(220, 0, 0)),
    "c": (27, QColor(0, 0, 0), QColor(0, 0, 0), QColor(245, 139, 87)),
    "d": (25, QColor(0, 0, 0), QColor(0, 0, 0), QColor(210, 178, 135)),
    "n": (21, QColor(200, 190, 165), None, QColor(0, 0, 0, 190)),
    "u": (27, QColor(255, 255, 255), QColor(255, 255, 255), QColor(188, 96, 37)),  # NeverSink unique
    "w": (21, QColor(200, 200, 200), None, QColor(0, 0, 0, 190)),  # plain white base
}

DROPS = [  # name, style, world x, world y
    ("Exalted Orb", "c", 700, 520), ("Orb of Alchemy", "d", 1150, 700),
    ("Divine Orb", "s", 980, 380), ("2,481 Gold", "n", 820, 820),
    ("Regal Orb", "n", 1350, 450), ("3x Chaos Orb", "a", 1250, 600),
    ("Orb of Annulment", "a", 560, 690), ("Essence of Electricity", "d", 1500, 760),
    ("Sapphire Ring", "n", 600, 360), ("Exalted Orb", "c", 1420, 330),
    ("Silk Robe", "u", 1000, 880), ("Silk Robe", "w", 1300, 920),
]


class DemoWindow(QWidget):
    def __init__(self) -> None:
        super().__init__()
        self.setWindowTitle(DEMO_TITLE)
        self.resize(1920, 1080)
        rng = np.random.default_rng(3)
        small = rng.integers(10, 60, size=(270, 480), dtype=np.uint8)
        big = np.kron(small, np.ones((8, 8), dtype=np.uint8))  # 2160x3840 blotchy ground
        rgb = np.dstack([big + 12, big + 6, big]).astype(np.uint8)
        self._bg_arr = np.ascontiguousarray(rgb)
        img = QImage(self._bg_arr.data, rgb.shape[1], rgb.shape[0], rgb.shape[1] * 3, QImage.Format_RGB888)
        self.bg = QPixmap.fromImage(img)
        self.t0 = time.time()
        self.timer = QTimer(self)
        self.timer.timeout.connect(self.update)
        self.timer.start(33)

    def camera(self) -> tuple[float, float]:
        t = time.time() - self.t0
        return 300 * math.sin(t / 4), 160 * math.sin(t / 3)

    def paintEvent(self, _):
        now = time.time()
        gap = now - getattr(self, "_last_paint", now)
        self._last_paint = now
        if gap > 0.15 and __import__("os").environ.get("LOOTLENS_TRACE"):
            import logging
            logging.getLogger("lootlens.demo").info("TRACE demo paint gap %.0f ms", gap * 1000)
        p = QPainter(self)
        cx, cy = self.camera()
        p.drawPixmap(int(-900 - cx), int(-500 - cy), self.bg)
        p.setPen(QColor(220, 200, 160))
        p.setFont(QFont("Georgia", 16))
        p.drawText(20, 30, "Fake PoE2 window - LootLens should price the currency labels")
        n = min(len(DROPS), int((time.time() - self.t0) / 1.2) + 1)
        for name, style, wx, wy in DROPS[:n]:
            px, fg, border, bg = STYLES[style]
            font = QFont("Georgia", px)
            font.setPixelSize(px)
            fm = QFontMetrics(font)
            tw, th = fm.horizontalAdvance(name), fm.height()
            x, y = wx - cx * 1.0 - tw / 2, wy - cy - th / 2
            r = QRectF(x - 12, y - 5, tw + 24, th + 10)
            p.setPen(QPen(border, 2) if border else Qt.NoPen)
            p.setBrush(bg)
            p.drawRect(r)
            p.setFont(font)
            p.setPen(fg)
            p.drawText(r, Qt.AlignCenter, name)
        # A hover tooltip that pops up for 2 s every 4 s (like hovering an item in the stash).
        el = int(time.time() - self.t0)
        if el % 4 < 2 and el > 3:
            self._tooltip(p, 1180, 140, (el // 4) % 2)
        p.end()

    def _tooltip(self, p: QPainter, x: int, y: int, kind: int = 0) -> None:
        if kind == 0:
            lines = [("Vaal Orb", 24, QColor(170, 158, 130)), ("Stack Size: 4/20", 18, QColor(127, 127, 127)),
                     ("Corrupts an item, modifying it unpredictably", 18, QColor(127, 127, 127))]
        else:  # a normal-rarity base item, as hovered in the stash
            lines = [("Heavy Belt", 24, QColor(200, 200, 200)), ("Requires: Level 40", 18, QColor(127, 127, 127)),
                     ("Item Level: 81", 18, QColor(127, 127, 127))]
        p.setPen(QPen(QColor(120, 100, 70), 2))
        p.setBrush(QColor(8, 8, 8, 240))
        p.drawRect(QRectF(x - 230, y - 10, 460, 120))
        yy = y
        for text, px, col in lines:
            f = QFont("Georgia", px)
            f.setPixelSize(px)
            p.setFont(f)
            p.setPen(col)
            p.drawText(QRectF(x - 230, yy, 460, px + 10), Qt.AlignCenter, text)
            yy += px + 16
