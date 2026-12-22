"""Fast label follower: keeps price badges glued to their labels.

OCR is slow (~250 ms per 1440p frame), so on its own a badge lags behind a
moving label and lingers after the label is gone. The follower takes the
labels OCR found, keeps a small grayscale template of each, and re-finds
them up to 60 times a second (DXGI capture, normalised cross-correlation at
half resolution with sub-pixel peak refinement).

Smoothness: ground labels are fixed in the world, so when the player moves
they all shift by the same camera motion. Each tick we estimate that one
shared displacement (median over matched labels) and move every ground badge
by it, pulling gently towards each label's own measurement. Per-label
matching noise therefore no longer shakes the badges, and the overlay can
extrapolate with the camera velocity between ticks to hide capture latency.
"""
from __future__ import annotations

import logging
import statistics
import threading
import time
from dataclasses import dataclass, field

import cv2
import numpy as np
from PySide6.QtCore import QThread, Signal

from .capture import make_capture

log = logging.getLogger(__name__)
TRACE = bool(__import__("os").environ.get("LOOTLENS_TRACE"))
trace = logging.getLogger("lootlens.trace")

SCALE = 0.5  # matching resolution
MATCH_MIN = 0.62  # NCC score to accept a match
PULL = 0.3  # how strongly a ground badge is pulled to its own measurement per tick
SNAP_PX = 14.0  # own measurement this far from the consensus -> trust it instead


@dataclass
class FollowItem:
    id: int
    x: float  # client coords, full resolution
    y: float
    w: float
    h: float
    tpl: np.ndarray | None  # half-res grayscale template
    payload: dict = field(default_factory=dict)  # what the overlay draws
    misses: int = 0
    visible: bool = True
    fresh: bool = True  # just added -> search a wider area once
    hover: bool = False  # tooltips move with the cursor, not the camera
    score: float = 0.0  # last match score


@dataclass
class Frame:
    """What the overlay paints: positions at time `t` plus camera velocity."""
    items: list
    t: float
    vx: float
    vy: float


def make_template(gray_half: np.ndarray, x: float, y: float, w: float, h: float) -> np.ndarray | None:
    pad = 0.35 * h
    x0, y0 = int((x - pad) * SCALE), int((y - pad * 0.6) * SCALE)
    x1, y1 = int((x + w + pad) * SCALE), int((y + h + pad * 0.6) * SCALE)
    H, W = gray_half.shape
    if x0 < 0 or y0 < 0 or x1 > W or y1 > H or x1 - x0 < 8 or y1 - y0 < 6:
        return None  # keep the padding geometry exact: skip edge labels
    tpl = gray_half[y0:y1, x0:x1].copy()
    return tpl if float(tpl.std()) > 4.0 else None  # flat patch can't be tracked


def to_gray_half(bgra: np.ndarray) -> np.ndarray:
    g = cv2.cvtColor(bgra, cv2.COLOR_BGRA2GRAY)
    return cv2.resize(g, None, fx=SCALE, fy=SCALE, interpolation=cv2.INTER_AREA)


def _subpixel(res: np.ndarray, loc: tuple[int, int]) -> tuple[float, float]:
    """Parabolic interpolation of the correlation peak."""
    x, y = loc
    dx = dy = 0.0
    if 0 < x < res.shape[1] - 1:
        l, c, r = res[y, x - 1], res[y, x], res[y, x + 1]
        den = l - 2 * c + r
        if den < 0:
            dx = float(np.clip(0.5 * (l - r) / den, -0.5, 0.5))
    if 0 < y < res.shape[0] - 1:
        u, c, d = res[y - 1, x], res[y, x], res[y + 1, x]
        den = u - 2 * c + d
        if den < 0:
            dy = float(np.clip(0.5 * (u - d) / den, -0.5, 0.5))
    return x + dx, y + dy


class VelocityEstimator:
    """Camera speed from cumulative camera position over a short sliding window.

    Differencing consecutive frames over their (irregular) wall-clock gap is
    very noisy: frames reach us 5-40 ms apart for a steady game frame rate. The
    slope over ~90 ms averages that timing noise away, and still reacts to
    stops and turns within ~one window."""

    def __init__(self, window_s: float = 0.09, min_samples: int = 3) -> None:
        self.window_s, self.min_samples = window_s, min_samples
        self.cx = self.cy = 0.0
        self.s: list[tuple[float, float, float]] = []

    def reset(self) -> None:
        self.cx = self.cy = 0.0
        self.s.clear()

    def add(self, t: float, dx: float, dy: float) -> tuple[float, float]:
        self.cx += dx
        self.cy += dy
        self.s.append((t, self.cx, self.cy))
        while len(self.s) > 2 and t - self.s[0][0] > self.window_s:
            self.s.pop(0)
        if len(self.s) < self.min_samples:
            return 0.0, 0.0
        t0, x0, y0 = self.s[0]
        span = t - t0
        if span < 0.03:
            return 0.0, 0.0
        return (self.cx - x0) / span, (self.cy - y0) / span


class Follower(QThread):
    moved = Signal(object)  # Frame

    def __init__(self, hz: float = 60.0) -> None:
        super().__init__()
        self.period = 1.0 / hz
        self._lock = threading.Lock()
        self._items: dict[int, FollowItem] = {}
        self._rect: tuple[int, int, int, int] | None = None
        self._active = False
        self._stop = threading.Event()
        self.vx = self.vy = 0.0  # camera velocity, px/s
        self._vel = VelocityEstimator()
        self._last_t = time.perf_counter()
        self.tick_ms = 0.0
        self.backend = "?"

    def stop(self) -> None:
        self._stop.set()

    def sync(self, rect, active: bool, items: list[FollowItem]) -> None:
        """Called with every OCR result. Items the follower already tracks keep
        their (fresher) position; new ones are added; vanished ones dropped."""
        with self._lock:
            self._rect, self._active = rect, active
            if not active:
                self._items.clear()
                return
            new: dict[int, FollowItem] = {}
            for it in items:
                old = self._items.get(it.id)
                if old is not None:
                    old.payload, old.hover = it.payload, it.hover
                    if it.tpl is not None and it.misses == 0:  # seen in this OCR frame
                        # Swapping the template of a label we're locked onto would
                        # nudge the badge (each OCR crop is offset by a pixel or
                        # two). Only take the new one when tracking got weak.
                        if not old.visible:  # OCR sees it again: jump there and re-acquire
                            old.tpl = it.tpl
                            old.x, old.y, old.w, old.h = it.x, it.y, it.w, it.h
                            old.fresh = True
                        elif old.score < 0.75:
                            old.tpl = it.tpl
                            old.w, old.h = it.w, it.h
                    new[it.id] = old
                elif it.tpl is not None and it.misses == 0:
                    new[it.id] = it
            self._items = new

    def run(self) -> None:
        cap = make_capture()
        self.backend = cap.name
        log.info("follower capture backend: %s", cap.name)
        try:
            while not self._stop.is_set():
                t0 = time.perf_counter()
                try:
                    self._tick(cap)
                except Exception:
                    log.exception("follower tick failed")
                self.tick_ms = (time.perf_counter() - t0) * 1000
                self._stop.wait(max(0.002, self.period - (time.perf_counter() - t0)))
        finally:
            cap.close()

    def _tick(self, cap) -> None:
        with self._lock:
            rect, active = self._rect, self._active
            items = list(self._items.values())
        now = time.perf_counter()
        if not active or not rect or not items:
            self.vx = self.vy = 0.0
            self._vel.reset()
            self._last_t = now
            self.moved.emit(Frame([], now, 0.0, 0.0))
            return
        dt = max(1e-3, now - self._last_t)  # time since the last NEW screen frame
        left, top, W, H = rect
        # Predict where labels are now from the camera velocity, then search there.
        px, py = self.vx * dt, self.vy * dt
        boxes = []
        for it in items:
            m = (3.0 if it.fresh or not it.visible else 1.2) * max(it.h * 2.0, 40)
            if it.fresh or not it.visible:  # OCR positions are ~0.25 s old: widen by the camera speed
                m = max(m, 0.45 * max(abs(self.vx), abs(self.vy)) + 60)
            cx, cy = (it.x, it.y) if it.hover else (it.x + px, it.y + py)
            boxes.append((max(0, cx - m), max(0, cy - m * 0.7), min(W, cx + it.w + m), min(H, cy + it.h + m * 0.7)))
        gx0, gy0 = int(min(b[0] for b in boxes)), int(min(b[1] for b in boxes))
        gx1, gy1 = int(max(b[2] for b in boxes)), int(max(b[3] for b in boxes))
        if gx1 - gx0 < 16 or gy1 - gy0 < 16:
            return
        frame = cap.grab(left + gx0, top + gy0, gx1 - gx0, gy1 - gy0)
        if not cap.last_new and not any(it.fresh for it in items):
            return  # the game hasn't presented a new frame: nothing moved, don't fake "0 px"
        self._last_t = now
        gray = to_gray_half(frame)

        meas: dict[int, tuple[float, float]] = {}
        for it, (bx0, by0, bx1, by1) in zip(items, boxes):
            if it.tpl is None:
                continue
            sx0, sy0 = int((bx0 - gx0) * SCALE), int((by0 - gy0) * SCALE)
            sx1, sy1 = int((bx1 - gx0) * SCALE), int((by1 - gy0) * SCALE)
            region = gray[sy0:sy1, sx0:sx1]
            th, tw = it.tpl.shape
            if region.shape[0] < th or region.shape[1] < tw:
                continue
            res = cv2.matchTemplate(region, it.tpl, cv2.TM_CCOEFF_NORMED)
            _, score, _, loc = cv2.minMaxLoc(res)
            it.score = float(score)
            if score >= MATCH_MIN:
                fx, fy = _subpixel(res, loc)
                pad = 0.35 * it.h
                meas[it.id] = (gx0 + (sx0 + fx) / SCALE + pad, gy0 + (sy0 + fy) / SCALE + pad * 0.6)

        # Shared camera displacement from ground labels that were already locked on.
        d = [(meas[it.id][0] - it.x, meas[it.id][1] - it.y)
             for it in items if it.id in meas and not it.hover and it.visible and not it.fresh]
        if d:
            dx, dy = statistics.median(v[0] for v in d), statistics.median(v[1] for v in d)
        else:
            dx, dy = px, py
        self.vx, self.vy = self._vel.add(now, dx, dy)

        shown = []
        with self._lock:
            for it in items:
                m = meas.get(it.id)
                if it.hover:
                    if m:
                        it.x, it.y = m
                elif m is None:
                    it.x += dx
                    it.y += dy
                else:
                    ex, ey = it.x + dx, it.y + dy  # consensus prediction
                    rx, ry = m[0] - ex, m[1] - ey
                    if it.fresh or abs(rx) > SNAP_PX or abs(ry) > SNAP_PX:
                        it.x, it.y = m
                    else:
                        it.x, it.y = ex + PULL * rx, ey + PULL * ry
                if m:
                    it.misses, it.visible, it.fresh = 0, True, False
                else:
                    it.misses += 1
                    if it.misses >= 3:
                        it.visible = False
                if it.visible:
                    shown.append(FollowItem(it.id, it.x, it.y, it.w, it.h, None, it.payload, hover=it.hover))
        if TRACE:
            trace.info("FT %.4f dt=%.1fms new=%d d=(%.2f,%.2f) v=(%.0f,%.0f) %s", now, dt * 1000, cap.last_new,
                       dx, dy, self.vx, self.vy,
                       " ".join(f"{i.id}:{i.x:.1f},{i.y:.1f}@{i.score:.2f}" for i in items[:6]))
        self.moved.emit(Frame(shown, now, self.vx, self.vy))
