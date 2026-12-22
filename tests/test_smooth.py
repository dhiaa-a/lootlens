"""Simulated camera + irregular tracker ticks + 110 Hz paints: compare badge strategies."""
from __future__ import annotations

import math
import random
from types import SimpleNamespace

import numpy as np

from lootlens.follower import VelocityEstimator
from lootlens.smooth import BadgeSmoother


def cam(t: float) -> float:
    """Camera x: cruise at 600 px/s, stop, then reverse (accel/decel events)."""
    if t < 1.0:
        return 600 * t
    if t < 1.4:
        return 600 + 600 * (t - 1.0) - 750 * (t - 1.0) ** 2  # decelerate to 0 in 0.8s... clipped below
    return cam_hold(t)


def cam_hold(t: float) -> float:
    return 600 + 600 * 0.4 - 750 * 0.16 + (0.0 if t < 1.8 else -500 * (t - 1.8))


def simulate(strategy: str, seed: int = 3):
    rnd = random.Random(seed)
    est, sm = VelocityEstimator(), BadgeSmoother()
    label_world = 5000.0  # label fixed in the world; screen x = label_world - cam(t)
    t, next_tick, next_paint = 0.0, 0.0, 0.0
    meas_x = label_world - cam(0)
    frame_t, v = 0.0, 0.0
    prev_cam = cam(0)
    errs, steps, last_disp = [], [], None
    while t < 2.6:
        if t >= next_tick:  # tracker tick: sees the latest game frame (16.7 ms cadence)
            ft = math.floor(t / 0.0167) * 0.0167
            c = cam(ft)
            meas_x = label_world - c + rnd.gauss(0, 0.3)
            v = est.add(t, -(c - prev_cam), 0.0)[0]
            prev_cam, frame_t = c, t
            next_tick = t + rnd.choice([0.008, 0.012, 0.017, 0.017, 0.022, 0.031])
        if t >= next_paint:
            item = SimpleNamespace(id=1, x=meas_x, y=0.0, hover=False)
            if strategy == "capped":
                age = min(t - frame_t, 0.014)
                disp = meas_x + v * age
            else:
                disp = sm.update(t, frame_t, v, 0.0, [item])[1][0]
            true_x = label_world - cam(t - 0.0)
            errs.append(disp - true_x)
            if last_disp is not None:
                steps.append(disp - last_disp)
            last_disp = disp
            next_paint = t + 0.0091
        t += 0.001
    errs, steps = np.array(errs[20:]), np.array(steps[20:])
    jerk = np.abs(np.diff(steps))
    return np.abs(errs).mean(), np.percentile(np.abs(errs), 95), jerk.mean(), np.percentile(jerk, 95)


def test_dead_reckoning_beats_capped_prediction():
    old, new = simulate("capped"), simulate("smooth")
    print("capped  : err mean %.2f p95 %.2f | jerk mean %.2f p95 %.2f" % old)
    print("smoothed: err mean %.2f p95 %.2f | jerk mean %.2f p95 %.2f" % new)
    assert new[2] < 0.6 * old[2], (old, new)  # visibly less jerky
    assert new[1] < 12.0  # and still glued to the label
