"""Follower accuracy/jitter on a panning scene, through a fake capture."""
from __future__ import annotations

import sys
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
from make_synthetic import render  # noqa: E402

from lootlens.follower import FollowItem, Follower, make_template, to_gray_half

LABELS = [("Divine Orb", "s_tier", (1500, 700)), ("Exalted Orb", "c_tier", (1000, 800)),
          ("Orb of Alchemy", "d_tier", (1800, 1000)), ("3x Chaos Orb", "a_tier", (1200, 600))]
VIEW = (2560, 1440)


class PanCapture:
    """The 'screen' is a VIEW-sized window into a larger world image."""
    name = "fake"
    last_new = True

    def __init__(self, world: np.ndarray) -> None:
        self.world, self.cx, self.cy = world, 200.0, 200.0

    def grab(self, left, top, w, h):
        x, y = int(round(self.cx)) + left, int(round(self.cy)) + top
        return self.world[y:y + h, x:x + w]


def test_badges_follow_pan_without_jitter():
    world = np.array(render(LABELS, size=(3000, 1900)).convert("RGBA"))[:, :, [2, 1, 0, 3]]
    cap = PanCapture(world)
    # label text boxes in screen coords at the start (find them via the same OCR-free geometry:
    # approximate boxes around each label centre are fine for templates)
    first = cap.grab(0, 0, *VIEW)
    gray = to_gray_half(first)
    items = []
    for i, (_, _, (wx, wy)) in enumerate(LABELS):
        x, y, w, h = wx - 200 - 70, wy - 200 - 14, 140, 28
        items.append(FollowItem(i, x, y, w, h, make_template(gray, x, y, w, h), {"value_ex": 1}))
    f = Follower()
    f.sync((0, 0, *VIEW), True, items)
    frames = []
    f.moved.connect(frames.append)
    errs = []
    for step in range(40):
        cap.cx += 9.0
        cap.cy -= 4.0
        f._tick(cap)
        fr = frames[-1]
        assert len(fr.items) == len(LABELS)
        for it in fr.items:
            wx, wy = LABELS[it.id][2]
            true_x = wx - 70 - round(cap.cx)
            true_y = wy - 14 - round(cap.cy)
            errs.append((it.x - true_x, it.y - true_y))
    e = np.array(errs[20:])  # after settling
    assert np.abs(e).max() < 3.0, e
    assert e.std(axis=0).max() < 1.0  # no visible shake


def test_badge_hides_when_label_disappears():
    world = np.array(render(LABELS[:1], size=(3000, 1900)).convert("RGBA"))[:, :, [2, 1, 0, 3]]
    cap = PanCapture(world)
    gray = to_gray_half(cap.grab(0, 0, *VIEW))
    x, y = 1500 - 200 - 70, 700 - 200 - 14
    f = Follower()
    f.sync((0, 0, *VIEW), True, [FollowItem(0, x, y, 140, 28, make_template(gray, x, y, 140, 28), {"value_ex": 1})])
    frames = []
    f.moved.connect(frames.append)
    f._tick(cap)
    assert len(frames[-1].items) == 1
    blank = np.array(render([], size=(3000, 1900)).convert("RGBA"))[:, :, [2, 1, 0, 3]]
    cap.world = blank  # picked up
    for _ in range(3):
        f._tick(cap)
    assert frames[-1].items == []


def test_repeated_screen_frame_does_not_stall_velocity():
    """DXGI returns the previous image when the game hasn't presented a new
    frame. Those ticks must not be read as 'the camera stopped'."""
    world = np.array(render(LABELS, size=(3000, 1900)).convert("RGBA"))[:, :, [2, 1, 0, 3]]
    cap = PanCapture(world)
    gray = to_gray_half(cap.grab(0, 0, *VIEW))
    items = []
    for i, (_, _, (wx, wy)) in enumerate(LABELS):
        x, y = wx - 270, wy - 214
        items.append(FollowItem(i, x, y, 140, 28, make_template(gray, x, y, 140, 28), {"value_ex": 1}))
    f = Follower()
    f.sync((0, 0, *VIEW), True, items)
    vs = []
    f.moved.connect(lambda fr: vs.append(fr.vx))
    import time as _t
    for step in range(30):
        cap.cx += 6.0
        cap.last_new = True
        f._tick(cap)
        _t.sleep(0.004)
        cap.last_new = False  # duplicate frame between game frames
        f._tick(cap)
        _t.sleep(0.004)
    # velocity stays negative (labels move left) and never collapses towards 0
    tail = vs[-15:]
    assert all(v < -200 for v in tail), tail


def test_velocity_estimator_is_stable_with_irregular_frame_times():
    import math
    import random
    from lootlens.follower import VelocityEstimator
    rnd = random.Random(1)
    est, t, prev, vs = VelocityEstimator(), 0.0, 0.0, []
    for _ in range(150):
        t += rnd.choice([0.008, 0.012, 0.017, 0.017, 0.022, 0.031])      # our ticks: irregular
        frame_time = math.floor(t / 0.0167) * 0.0167                     # latest game frame shown
        pos = 600.0 * frame_time                                          # camera moves 600 px/s
        vs.append(est.add(t, pos - prev, 0.0)[0])
        prev = pos
    tail = vs[40:]
    assert abs(np.mean(tail) - 600) < 60 and np.std(tail) < 90, (np.mean(tail), np.std(tail))


def test_velocity_estimator_stops_quickly():
    from lootlens.follower import VelocityEstimator
    est, t, v = VelocityEstimator(), 0.0, 0.0
    for _ in range(20):
        t += 0.0167
        v = est.add(t, 10.0, 0.0)[0]
    assert v > 500
    for _ in range(8):  # camera stops
        t += 0.0167
        v = est.add(t, 0.0, 0.0)[0]
    assert abs(v) < 80
