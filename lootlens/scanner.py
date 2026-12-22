"""Background thread: find the PoE2 window, capture it, OCR it, track drops."""
from __future__ import annotations

import logging
import threading
import time
from dataclasses import dataclass, field

import mss
import numpy as np
from PySide6.QtCore import QThread, Signal

from . import win32
from .clientlog import ClientLogTail, find_client_log
from .config import Config
from .matcher import ItemMatcher
from .ocr import WindowsOcr
from .pipeline import Pipeline
from .prices import PriceBook
from .follower import FollowItem, make_template, to_gray_half
from .tracker import DropEvent, DropTracker, Track
from .valuation import value_label

log = logging.getLogger(__name__)
TRACE = bool(__import__("os").environ.get("LOOTLENS_TRACE"))


@dataclass
class ScanResult:
    rect: tuple[int, int, int, int] | None  # game client area on screen
    active: bool  # game window found and in the foreground
    tracks: list[Track] = field(default_factory=list)
    events: list[DropEvent] = field(default_factory=list)
    ocr_ms: float = 0.0
    status: str = ""
    zone: str | None = None


def _clamp(rect, mon) -> tuple[int, int, int, int] | None:
    """Intersect the game's client area with the visible desktop. A borderless
    window can be a few pixels larger than the screen; capturing off-screen
    pixels fails or returns black."""
    left, top, w, h = rect
    x0, y0 = max(left, mon["left"]), max(top, mon["top"])
    x1 = min(left + w, mon["left"] + mon["width"])
    y1 = min(top + h, mon["top"] + mon["height"])
    if x1 - x0 < 200 or y1 - y0 < 200:
        return None
    return x0, y0, x1 - x0, y1 - y0


class Scanner(QThread):
    result = Signal(object)

    def __init__(self, cfg: Config, prices: PriceBook, own_hwnds: set[int], follower=None) -> None:
        super().__init__()
        self.follower = follower
        self.cfg = cfg
        self.prices = prices
        self.own_hwnds = own_hwnds  # overlay windows: being foreground still counts as "in game"
        self._stop = threading.Event()
        self._reset = threading.Event()
        self._snapshot = threading.Event()
        self._prices_version = -1.0

    def stop(self) -> None:
        self._stop.set()

    def request_reset(self) -> None:
        self._reset.set()

    def request_snapshot(self) -> None:
        self._snapshot.set()

    def _save_snapshot(self, frame: np.ndarray, fr) -> str:
        import json
        from PIL import Image
        from .config import APP_DIR
        out = APP_DIR / "snapshots"
        out.mkdir(parents=True, exist_ok=True)
        stem = out / time.strftime("frame-%Y%m%d-%H%M%S")
        Image.fromarray(frame[:, :, [2, 1, 0]].copy()).save(f"{stem}.png")
        data = {"ocr_ms": fr.ocr_ms,
                "lines": [vars(ln) | {"text": ln.text} for ln in fr.lines],
                "detections": [{"name": d.name, "qty": d.qty, "score": d.score, "kind": d.kind,
                                "text": d.line.text} for d in fr.detections]}
        with open(f"{stem}.json", "w", encoding="utf-8") as f:
            json.dump(data, f, indent=1)
        log.info("snapshot saved: %s.png", stem)
        return f"{stem}.png"

    def run(self) -> None:
        try:
            self._run()
        except Exception:
            log.exception("scanner crashed")
            self.result.emit(ScanResult(None, False, status="scanner crashed - see log"))

    def _run(self) -> None:
        try:
            from winrt import _winrt  # each thread using WinRT needs an apartment
            _winrt.init_apartment()
        except Exception:
            pass
        ocr = WindowsOcr()
        tracker = DropTracker()
        pipeline = Pipeline(ocr, ItemMatcher([], self.cfg.min_match_score), self.cfg.masks)
        hwnd = None
        log_path = find_client_log(self.cfg.client_log)
        client_log = ClientLogTail(log_path) if log_path else None
        log.info("Client.txt: %s", log_path or "not found (zone tracking off)")
        with mss.MSS() as sct:
            while not self._stop.is_set():
                t_start = time.perf_counter()
                if client_log is not None:
                    for zone in client_log.poll():
                        log.info("entered zone: %s", zone)
                        tracker.zone_changed()
                if self._reset.is_set():
                    tracker.reset()
                    self._reset.clear()
                if self.prices.updated_at != self._prices_version:
                    self._prices_version = self.prices.updated_at
                    pipeline.matcher = ItemMatcher(self.prices.names(), self.cfg.min_match_score)
                    log.info("matcher rebuilt with %d names", len(pipeline.matcher._choices))

                if hwnd is None or not win32.user32.IsWindow(hwnd):
                    hwnd = win32.find_window(self.cfg.window_title)
                rect = win32.client_rect_on_screen(hwnd) if hwnd else None
                if rect:
                    rect = _clamp(rect, sct.monitors[0])
                fg = win32.foreground_window()
                active = bool(rect) and (not self.cfg.require_focus or fg == hwnd or fg in self.own_hwnds)
                if not active:
                    status = "waiting for Path of Exile 2..." if not hwnd else "game not focused"
                    self.result.emit(ScanResult(rect, False, status=status))
                    if self.follower:
                        self.follower.sync(rect, False, [])
                    self._sleep(0.5)
                    continue

                left, top, w, h = rect
                tracker.set_frame_height(h)
                shot = sct.grab({"left": left, "top": top, "width": w, "height": h})
                frame = np.frombuffer(shot.bgra, dtype=np.uint8).reshape(shot.height, shot.width, 4)
                fr = pipeline.process(frame)
                # Price every match; drop the ones that aren't loot (e.g. a plain
                # white "Ring" base that only shares a name with a unique's base).
                priced = []
                for d in fr.detections:
                    pay = value_label(self.prices, d.name, d.qty, d.style)
                    if pay is not None:
                        priced.append((d, pay))
                fr.detections = [d for d, _ in priced]
                snap_note = ""
                if self._snapshot.is_set():
                    self._snapshot.clear()
                    snap_note = " · saved " + self._save_snapshot(frame, fr).rsplit("\\", 1)[-1]
                now = time.time()
                confirmed = tracker.update(fr.detections, now)
                if TRACE:
                    dump = __import__("os").environ.get("LOOTLENS_DUMP")
                    if dump:
                        from PIL import Image
                        Image.fromarray(frame[:, :, [2, 1, 0]].copy()).save(
                            f"{dump}/{time.time():.3f}.jpg", quality=70)
                    log.info("TRACE cam=(%.0f,%.0f) dets=%s new=%s tracks=%s", tracker.cam_x, tracker.cam_y,
                             [(d.name[:10], round(d.line.cx), round(d.line.cy)) for d in fr.detections],
                             [c.name[:10] for c in confirmed],
                             [(t.id, t.name[:10], round(t.cx), round(t.cy), t.hits) for t in tracker.tracks])
                gray_half = to_gray_half(frame) if self.follower else None
                for d, pay in priced:
                    for t in tracker.tracks:
                        if t.last_seen == now and t.name == d.name and t.x == d.line.x and t.y == d.line.y:
                            t.payload = dict(pay, hover=t.kind == "hover", qty=max(t.qty, pay["qty"]))
                            t.value_ex = pay["value_ex"]
                            if gray_half is not None:
                                t.tpl = make_template(gray_half, t.x, t.y, t.w, t.h)
                            break
                events = [DropEvent(t.payload.get("label", t.name), t.qty, t.value_ex, now) for t in confirmed]
                for ev in events:
                    log.info("drop: %sx %s = %s ex", ev.qty, ev.name, ev.value_ex)
                if self.follower:
                    self.follower.sync(rect, True, [
                        FollowItem(t.id, t.x, t.y, t.w, t.h, t.tpl, t.payload, misses=0 if t.last_seen == now else 1,
                                   hover=t.kind == "hover")
                        for t in tracker.tracks if t.tpl is not None and t.payload.get("kind") != "gold"])
                snapshot = [Track(**vars(t)) for t in tracker.visible()]
                self.result.emit(ScanResult(rect, True, snapshot, events, fr.ocr_ms,
                                            status=f"OCR {fr.ocr_ms:.0f} ms, {len(fr.lines)} lines{snap_note}",
                                            zone=client_log.zone if client_log else None))
                elapsed = time.perf_counter() - t_start
                self._sleep(max(0.03, self.cfg.scan_interval_ms / 1000 - elapsed))

    def _sleep(self, s: float) -> None:
        self._stop.wait(s)
