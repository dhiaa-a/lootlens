"""Badge position smoothing: dead reckoning corrected by measurements.

Tracking measures label positions ~50x/s at irregular times, while the overlay
repaints ~110x/s. Drawing "last measurement + speed*age" makes badges jump
whenever a measurement arrives (or the prediction cap kicks in). Instead each
badge keeps its own *displayed* position that

  1. moves continuously at the camera's speed on every paint (dead reckoning), and
  2. is pulled towards the newest measurement (extrapolated to now) with a
     short time constant, so drift and measurement noise are absorbed gently.

Speed error then only changes the slope slightly, never produces a jump, and a
late measurement doesn't stall the badge.
"""
from __future__ import annotations

import math


class BadgeSmoother:
    def __init__(self, tau: float = 0.030, latency: float = 0.0, max_stale: float = 0.12,
                 snap_px: float = 80.0) -> None:
        self.tau, self.latency, self.max_stale, self.snap_px = tau, latency, max_stale, snap_px
        self.pos: dict[int, tuple[float, float]] = {}
        self._t: float | None = None

    def update(self, now: float, frame_t: float, vx: float, vy: float, items: list) -> dict[int, tuple[float, float]]:
        dt = 0.0 if self._t is None else min(max(0.0, now - self._t), 0.05)
        self._t = now
        age = min(max(0.0, now - frame_t), self.max_stale)
        fresh_data = (now - frame_t) <= self.max_stale  # stalled tracker: don't coast on stale speed
        k = 1.0 - math.exp(-dt / self.tau) if dt > 0 else 1.0
        out: dict[int, tuple[float, float]] = {}
        for it in items:
            if it.hover:  # tooltips follow the cursor, not the camera
                tx, ty, ax, ay = it.x, it.y, 0.0, 0.0
            else:
                lead = max(0.0, age + self.latency)
                tx, ty = it.x + vx * lead, it.y + vy * lead
                ax, ay = (vx * dt, vy * dt) if fresh_data else (0.0, 0.0)
            old = self.pos.get(it.id)
            if old is None or abs(tx - old[0]) > self.snap_px or abs(ty - old[1]) > self.snap_px:
                out[it.id] = (tx, ty)
            else:
                x, y = old[0] + ax, old[1] + ay
                out[it.id] = (x + (tx - x) * k, y + (ty - y) * k)
        self.pos = out
        return out
