"""Screen capture backends.

DXGI desktop duplication (via dxcam) is much cheaper than GDI BitBlt (mss)
and only produces a frame when the screen actually changed. We use it when the
game sits on a monitor dxcam can open, and fall back to mss otherwise.
Both honour WDA_EXCLUDEFROMCAPTURE, so our overlay never appears in frames.
"""
from __future__ import annotations

import logging
import re

import mss
import numpy as np

log = logging.getLogger(__name__)


class MssCapture:
    name = "gdi"

    def __init__(self) -> None:
        self._sct = mss.MSS()
        self.last_new = True  # GDI always returns a fresh image

    def grab(self, left: int, top: int, w: int, h: int) -> np.ndarray:
        shot = self._sct.grab({"left": left, "top": top, "width": w, "height": h})
        return np.frombuffer(shot.bgra, dtype=np.uint8).reshape(shot.height, shot.width, 4)

    def monitors(self):
        return self._sct.monitors

    def close(self) -> None:
        self._sct.close()


class DxCapture:
    """One DXGI duplicator per monitor; keeps the last full frame because
    dxcam returns None when nothing changed on screen."""
    name = "dxgi"

    def __init__(self) -> None:
        import dxcam
        self._dxcam = dxcam
        self._fallback = MssCapture()
        self._cams: dict[int, object] = {}
        self._last: dict[int, np.ndarray] = {}
        self._outputs = self._parse_outputs(dxcam.output_info())
        # False when the screen had not changed since the previous grab: the
        # returned image is the old one, so it says nothing about motion.
        self.last_new = True

    @staticmethod
    def _parse_outputs(info: str) -> list[tuple[int, int, int, int, bool]]:
        # "Device[0] Output[0]: Res:(2560, 1440) Rot:0 Primary:True"
        outs = []
        for m in re.finditer(r"Device\[(\d+)\] Output\[(\d+)\]: Res:\((\d+), (\d+)\).*?Primary:(\w+)", info):
            outs.append((int(m.group(1)), int(m.group(2)), int(m.group(3)), int(m.group(4)), m.group(5) == "True"))
        return outs

    def _output_for(self, mon: dict) -> tuple[int, int] | None:
        primary = mon["left"] == 0 and mon["top"] == 0
        for dev, out, w, h, is_primary in self._outputs:
            if (w, h) == (mon["width"], mon["height"]) and is_primary == primary:
                return dev, out
        return None

    def monitors(self):
        return self._fallback.monitors()

    def grab(self, left: int, top: int, w: int, h: int) -> np.ndarray:
        mons = self._fallback.monitors()[1:]
        mon_i = next((i for i, m in enumerate(mons)
                      if m["left"] <= left < m["left"] + m["width"] and m["top"] <= top < m["top"] + m["height"]), None)
        self.last_new = True
        if mon_i is None:
            return self._fallback.grab(left, top, w, h)
        mon = mons[mon_i]
        if left + w > mon["left"] + mon["width"] or top + h > mon["top"] + mon["height"]:
            return self._fallback.grab(left, top, w, h)  # spans monitors
        cam = self._cams.get(mon_i)
        if cam is None:
            loc = self._output_for(mon)
            if loc is None:
                return self._fallback.grab(left, top, w, h)
            try:
                cam = self._dxcam.create(device_idx=loc[0], output_idx=loc[1], output_color="BGRA")
            except Exception as e:
                log.info("dxcam unavailable for monitor %d (%s); using GDI", mon_i, e)
                cam = False
            self._cams[mon_i] = cam
        if cam is False:
            return self._fallback.grab(left, top, w, h)
        frame = cam.grab()
        self.last_new = frame is not None
        if frame is None:
            frame = self._last.get(mon_i)
            if frame is None:
                self.last_new = True
                return self._fallback.grab(left, top, w, h)
        else:
            self._last[mon_i] = frame
        x0, y0 = left - mon["left"], top - mon["top"]
        return frame[y0:y0 + h, x0:x0 + w]

    def close(self) -> None:
        for cam in self._cams.values():
            if cam:
                try:
                    cam.release()
                except Exception:
                    pass
        self._fallback.close()


def make_capture():
    try:
        return DxCapture()
    except Exception as e:
        log.info("DXGI capture unavailable (%s); using GDI", e)
        return MssCapture()
