"""Frame -> OCR -> matched item detections. Pure and synchronous, so the same
code runs in the live scanner, the replay CLI and the tests."""
from __future__ import annotations

import time
from dataclasses import dataclass, replace

import numpy as np

from .matcher import Detection, ItemMatcher
from .ocr import OcrLine, WindowsOcr


@dataclass
class FrameResult:
    detections: list[Detection]
    lines: list[OcrLine]
    ocr_ms: float


def to_ocr_input(bgra: np.ndarray, masks: list[list[float]]) -> np.ndarray:
    """Grayscale (handles dark-on-light filter labels as well as light-on-dark)
    and black out HUD regions. Returns a BGRA image for Windows OCR."""
    b, g, r = bgra[..., 0].astype(np.float32), bgra[..., 1].astype(np.float32), bgra[..., 2].astype(np.float32)
    gray = (0.114 * b + 0.587 * g + 0.299 * r).astype(np.uint8)
    h, w = gray.shape
    for x0, y0, x1, y1 in masks:
        gray[int(y0 * h):int(y1 * h), int(x0 * w):int(x1 * w)] = 0
    out = np.empty((h, w, 4), dtype=np.uint8)
    out[..., 0] = out[..., 1] = out[..., 2] = gray
    out[..., 3] = 255
    return out


UNIQUE_BG = np.array([188, 96, 37], dtype=np.float32)  # NeverSink unique label background
UNIQUE_FG = np.array([175, 96, 37], dtype=np.float32)  # game default unique text colour


def label_colors(bgra: np.ndarray, x: int, y: int, w: int, h: int) -> tuple[np.ndarray, np.ndarray] | None:
    """(background RGB, text RGB) of the label under an OCR box.

    Pixels inside the text box split into two groups by luminance (Otsu):
    the larger group is the label background, the smaller one the glyphs."""
    H, W = bgra.shape[:2]
    x0, y0, x1, y1 = max(0, x), max(0, y), min(W, x + w), min(H, y + h)
    if x1 - x0 < 4 or y1 - y0 < 4:
        return None
    px = bgra[y0:y1, x0:x1, 2::-1].reshape(-1, 3).astype(np.float32)  # -> RGB
    lum = px @ np.array([0.299, 0.587, 0.114], dtype=np.float32)
    lum8 = lum.astype(np.uint8)
    hist = np.bincount(lum8, minlength=256).astype(np.float64)
    total, sum_all = hist.sum(), (hist * np.arange(256)).sum()
    best_t, best_v, wb, sb = 0, -1.0, 0.0, 0.0
    for t in range(256):  # Otsu threshold
        wb += hist[t]
        if wb == 0 or wb == total:
            continue
        sb += t * hist[t]
        mb, mf = sb / wb, (sum_all - sb) / (total - wb)
        v = wb * (total - wb) * (mb - mf) ** 2
        if v > best_v:
            best_t, best_v = t, v
    lo, hi = px[lum8 <= best_t], px[lum8 > best_t]
    if len(lo) == 0 or len(hi) == 0:
        return None
    bg, fg = (lo, hi) if len(lo) >= len(hi) else (hi, lo)
    return np.median(bg, axis=0), np.median(fg, axis=0)


def label_style(bgra: np.ndarray, x: int, y: int, w: int, h: int) -> str:
    c = label_colors(bgra, x, y, w, h)
    if c is None:
        return "other"
    bg, fg = c
    if np.linalg.norm(bg - UNIQUE_BG) < 50 or np.linalg.norm(fg - UNIQUE_FG) < 55:
        return "unique"
    if bg.min() > 200 and fg[0] > 170 and fg[1] < 90 and fg[2] < 90:
        return "stier"  # NeverSink top tier: red text on white
    return "other"


class Pipeline:
    def __init__(self, ocr: WindowsOcr, matcher: ItemMatcher, masks: list[list[float]]) -> None:
        self.ocr = ocr
        self.matcher = matcher
        self.masks = masks

    def process(self, bgra: np.ndarray) -> FrameResult:
        img = to_ocr_input(bgra, self.masks)
        t0 = time.perf_counter()
        h = img.shape[0]
        band = max(90, h // 8)  # ~180 px at 1440p: a couple of label rows per band
        lines = self.ocr.recognize_bands(img, band, overlap=max(24, band // 4))
        ms = (time.perf_counter() - t0) * 1000
        H, W = bgra.shape[:2]
        m = 6
        dets = [replace(d, style=label_style(bgra, d.line.x, d.line.y, d.line.w, d.line.h))
                for d in self.matcher.detect(lines)
                # a label cut by the window edge reads as a different, shorter name
                if d.line.x > m and d.line.y > m and d.line.x + d.line.w < W - m and d.line.y + d.line.h < H - m]
        return FrameResult(dets, lines, ms)
