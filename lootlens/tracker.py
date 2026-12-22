"""Follow ground labels across frames and turn them into drop events.

A label seen for the first time is a *candidate*. Once it shows up in
`confirm_hits` frames it becomes a confirmed drop and is counted exactly once.
Tracks survive short occlusions (spell effects, a monster walking over the
label). When the camera moves, every label shifts by roughly the same vector,
so we estimate that global shift and match against shifted positions.
"""
from __future__ import annotations

import itertools
import math
import statistics
import time
from dataclasses import dataclass, field

from .matcher import Detection


@dataclass
class Track:
    id: int
    name: str
    qty: int
    kind: str
    x: float
    y: float
    w: float
    h: float
    first_seen: float
    last_seen: float
    hits: int = 1
    counted: bool = False
    hover_votes: int = 0  # recent frames that read this label as a tooltip (sticky classification)
    value_ex: float | None = None
    payload: dict = field(default_factory=dict, repr=False)
    tpl: object = field(default=None, repr=False)  # follower template (half-res gray)

    @property
    def cx(self) -> float:
        return self.x + self.w / 2

    @property
    def cy(self) -> float:
        return self.y + self.h / 2


@dataclass
class DropEvent:
    name: str
    qty: int
    value_ex: float | None
    at: float


@dataclass
class Session:
    started: float = field(default_factory=time.time)
    total_ex: float = 0.0
    gold: int = 0
    drops: int = 0
    feed: list[DropEvent] = field(default_factory=list)

    def add(self, ev: DropEvent) -> None:
        if ev.name == "Gold":
            self.gold += ev.qty
        else:
            self.drops += 1
            self.total_ex += ev.value_ex or 0.0
        self.feed.insert(0, ev)
        del self.feed[40:]

    def per_hour(self) -> float:
        hours = max((time.time() - self.started) / 3600, 1 / 60)
        return self.total_ex / hours


class DropTracker:
    def __init__(self, frame_h: int = 1440, confirm_hits: int = 2, ttl_s: float = 2.0,
                 ghost_s: float = 600.0) -> None:
        self.confirm_hits = confirm_hits
        self.ttl_s = ttl_s
        self.ghost_s = ghost_s
        self.set_frame_height(frame_h)
        self.tracks: list[Track] = []
        # Counted drops that left the screen, in "world" coords: screen position
        # minus the accumulated camera shift (dead reckoning), so a label that
        # scrolls back into view minutes later is recognised, not recounted.
        self._ghosts: list[tuple[str, float, float, float]] = []  # name, wx, wy, last_seen
        self.cam_x = 0.0
        self.cam_y = 0.0
        self._ids = itertools.count(1)

    def set_frame_height(self, h: int) -> None:
        self.max_jump = 0.12 * h  # max label movement between frames (after shift)
        self.max_shift = 0.35 * h  # max camera movement between frames

    def reset(self) -> None:
        self.tracks.clear()
        self._ghosts.clear()
        self.cam_x = self.cam_y = 0.0

    def _estimate_shift(self, dets: list[Detection]) -> tuple[float, float]:
        """Camera motion between frames, by consensus.

        Every (detection, track) pair with the same name is a candidate
        displacement. All labels move together when the camera pans, so the
        displacement most pairs agree on wins; wrong pairings (two identical
        items, OCR flicker) are outvoted instead of skewing an average."""
        cands: list[tuple[float, float]] = []
        for d in dets:
            for t in self.tracks:
                if t.name == d.name and t.kind != "hover" and d.kind != "hover":
                    dx, dy = d.line.cx - t.cx, d.line.cy - t.cy
                    if math.hypot(dx, dy) <= self.max_shift:
                        cands.append((dx, dy))
        if not cands:
            return 0.0, 0.0
        tol = max(12.0, 0.25 * self.max_jump)
        best: list[tuple[float, float]] = []
        for cx, cy in cands:
            inl = [(x, y) for x, y in cands if abs(x - cx) <= tol and abs(y - cy) <= tol]
            if len(inl) > len(best) or (len(inl) == len(best) and math.hypot(cx, cy) < math.hypot(*best[0])):
                best = inl
        return statistics.fmean(x for x, _ in best), statistics.fmean(y for _, y in best)

    def update(self, dets: list[Detection], now: float | None = None) -> list[Track]:
        """Feed one frame of detections. Returns tracks that just got confirmed."""
        now = time.time() if now is None else now
        sx, sy = self._estimate_shift(dets)
        self.cam_x += sx
        self.cam_y += sy
        unmatched = set(range(len(self.tracks)))
        confirmed: list[Track] = []
        for d in sorted(dets, key=lambda d: -d.score):
            best_i, best_dist = None, None
            for i in unmatched:
                t = self.tracks[i]
                if t.name != d.name:
                    continue
                dist = min(math.hypot(d.line.cx - (t.cx + sx), d.line.cy - (t.cy + sy)),
                           math.hypot(d.line.cx - t.cx, d.line.cy - t.cy) * 1.25)  # unshifted fallback
                if dist <= self.max_jump and (best_dist is None or dist < best_dist):
                    best_i, best_dist = i, dist
            if best_i is not None:
                unmatched.discard(best_i)
                t = self.tracks[best_i]
                t.x, t.y, t.w, t.h = d.line.x, d.line.y, d.line.w, d.line.h
                t.last_seen = now
                t.hits += 1
                t.qty = max(t.qty, d.qty)
                # Stack counts only exist on tooltips, so once seen they stick; the
                # kind itself needs 2 of the last frames agreeing before it flips.
                t.hover_votes = min(4, t.hover_votes + 1) if d.kind == "hover" else max(0, t.hover_votes - 1)
                t.kind = "hover" if t.hover_votes >= 2 else "ground"
                if d.kind == "hover" and d.qty > 1:
                    t.hover_votes = 4
            elif self._overlaps_existing(d):
                continue  # duplicate reading of a label we already track (PoE never overlaps labels)
            else:
                t = Track(next(self._ids), d.name, d.qty, d.kind, d.line.x, d.line.y,
                          d.line.w, d.line.h, now, now, hover_votes=2 if d.kind == "hover" else 0)
                if self._revive_ghost(t):
                    t.counted, t.hits = True, self.confirm_hits
                self.tracks.append(t)
            if not t.counted and t.kind == "ground" and t.hits >= self.confirm_hits:
                t.counted = True
                confirmed.append(t)
        # Untouched tracks drift with the camera so they can be re-acquired.
        for i in unmatched:
            t = self.tracks[i]
            t.x += sx
            t.y += sy
        alive = []
        for t in self.tracks:
            if now - t.last_seen <= self.ttl_s:
                alive.append(t)
            elif t.counted:
                self._ghosts.append((t.name, t.cx - self.cam_x, t.cy - self.cam_y, t.last_seen))
        self.tracks = alive
        self._ghosts = [g for g in self._ghosts if now - g[3] <= self.ghost_s]
        return confirmed

    def _overlaps_existing(self, d: Detection) -> bool:
        for t in self.tracks:
            if t.name == d.name:
                if abs(d.line.cx - t.cx) < 0.6 * max(t.w, d.line.w) and abs(d.line.cy - t.cy) < 1.2 * max(t.h, d.line.h):
                    return True
        return False

    def _revive_ghost(self, t: Track) -> bool:
        """A counted label that vanished (walked out of view) and came back."""
        wx, wy = t.cx - self.cam_x, t.cy - self.cam_y
        best = None
        for g in self._ghosts:
            if g[0] != t.name:
                continue
            d = math.hypot(wx - g[1], wy - g[2])
            if d <= 3 * self.max_jump and (best is None or d < best[0]):
                best = (d, g)
        if best:
            self._ghosts.remove(best[1])
            return True
        return False

    def zone_changed(self) -> None:
        """New area: nothing on screen can be a previously counted label."""
        self.tracks.clear()
        self._ghosts.clear()
        self.cam_x = self.cam_y = 0.0

    def visible(self, now: float | None = None, fresh_s: float = 0.6) -> list[Track]:
        now = time.time() if now is None else now
        return [t for t in self.tracks if now - t.last_seen <= fresh_s]
