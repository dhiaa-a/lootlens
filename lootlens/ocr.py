"""Thin wrapper around the Windows built-in OCR engine (Windows.Media.Ocr).

Why Windows OCR: it ships with Windows 10/11, needs no model download, runs on
the CPU in ~50-200 ms for a 1440p frame, and returns per-word bounding boxes
which we need to place price badges next to the ground labels.
"""
from __future__ import annotations

import asyncio
from dataclasses import dataclass

import numpy as np
from winrt.windows.globalization import Language
from winrt.windows.graphics.imaging import BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap
from winrt.windows.media.ocr import OcrEngine
from winrt.windows.storage.streams import DataWriter


@dataclass(frozen=True)
class OcrLine:
    text: str
    x: int
    y: int
    w: int
    h: int

    @property
    def cx(self) -> float:
        return self.x + self.w / 2

    @property
    def cy(self) -> float:
        return self.y + self.h / 2


class WindowsOcr:
    def __init__(self, language: str = "en-US") -> None:
        lang = Language(language)
        if not OcrEngine.is_language_supported(lang):
            raise RuntimeError(
                f"Windows OCR language '{language}' is not installed. "
                "Add it in Settings > Time & language > Language & region."
            )
        self._engine = OcrEngine.try_create_from_language(lang)
        self._loop = asyncio.new_event_loop()
        self.max_dim = OcrEngine.max_image_dimension

    def recognize(self, bgra: np.ndarray, scale: float = 1.0) -> list[OcrLine]:
        """Run OCR on a HxWx4 BGRA uint8 image (whole image, one pass)."""
        return self._recognize_with_angle(bgra, scale)[0]

    def recognize_bands(self, bgra: np.ndarray, band_h: int, overlap: int) -> list[OcrLine]:
        """OCR in horizontal bands.

        Windows OCR estimates one global skew per image. On a busy game scene
        (textured ground, scattered labels) that estimate is often wrong by
        5-30 degrees and every line comes back as garbage. Thin bands contain
        few lines and little ground, so the skew stays at 0. A band that still
        reports a skew is split in two and retried once.
        """
        h = bgra.shape[0]
        out: list[OcrLine] = []
        y = 0
        while y < h:
            y0, y1 = max(0, y - overlap), min(h, y + band_h + overlap)
            out += self._band(bgra, y0, y1, retry=True)
            y += band_h
        return _dedupe(out)

    def _band(self, bgra: np.ndarray, y0: int, y1: int, retry: bool) -> list[OcrLine]:
        lines, angle = self._recognize_with_angle(np.ascontiguousarray(bgra[y0:y1]))
        if angle is not None and abs(angle) > 0.75:
            if not retry or y1 - y0 < 60:
                # Small skews still read fine (the matcher rejects junk text);
                # large ones mean the geometry and text are garbage.
                return [] if abs(angle) > 6 else [OcrLine(ln.text, ln.x, ln.y + y0, ln.w, ln.h) for ln in lines]
            mid = (y0 + y1) // 2
            ov = max(12, (y1 - y0) // 8)
            return self._band(bgra, y0, mid + ov, False) + self._band(bgra, mid - ov, y1, False)
        return [OcrLine(ln.text, ln.x, ln.y + y0, ln.w, ln.h) for ln in lines]

    def _recognize_with_angle(self, bgra: np.ndarray, scale: float = 1.0) -> tuple[list[OcrLine], float | None]:
        h, w = bgra.shape[:2]
        if max(h, w) > self.max_dim:
            raise ValueError(f"image {w}x{h} exceeds OCR max dimension {self.max_dim}")
        buf = np.ascontiguousarray(bgra, dtype=np.uint8)
        writer = DataWriter()
        writer.write_bytes(buf.tobytes())
        bitmap = SoftwareBitmap.create_copy_from_buffer(
            writer.detach_buffer(), BitmapPixelFormat.BGRA8, w, h, BitmapAlphaMode.PREMULTIPLIED
        )
        result = self._loop.run_until_complete(self._recognize(bitmap))
        lines: list[OcrLine] = []
        inv = 1.0 / scale
        for line in result.lines:
            words = list(line.words)
            if not words:
                continue
            xs = [wd.bounding_rect.x for wd in words]
            ys = [wd.bounding_rect.y for wd in words]
            x2 = [wd.bounding_rect.x + wd.bounding_rect.width for wd in words]
            y2 = [wd.bounding_rect.y + wd.bounding_rect.height for wd in words]
            lines.append(
                OcrLine(
                    text=line.text,
                    x=int(min(xs) * inv),
                    y=int(min(ys) * inv),
                    w=int((max(x2) - min(xs)) * inv),
                    h=int((max(y2) - min(ys)) * inv),
                )
            )
        return lines, result.text_angle

    async def _recognize(self, bitmap):
        return await self._engine.recognize_async(bitmap)


def _dedupe(lines: list[OcrLine]) -> list[OcrLine]:
    """Drop lines read twice in overlapping bands (keep the longer reading)."""
    kept: list[OcrLine] = []
    for ln in sorted(lines, key=lambda l: -len(l.text)):
        dup = False
        for k in kept:
            ix = max(0, min(ln.x + ln.w, k.x + k.w) - max(ln.x, k.x))
            iy = max(0, min(ln.y + ln.h, k.y + k.h) - max(ln.y, k.y))
            # A band edge can clip glyphs, so the same label may come back with
            # a shifted/shorter box: overlap OR same row + mostly same columns.
            same_row = abs(ln.cy - k.cy) <= 0.9 * max(ln.h, k.h)
            if ix * iy > 0.5 * min(ln.w * ln.h, k.w * k.h) or (same_row and ix > 0.5 * min(ln.w, k.w)):
                dup = True
                break
        if not dup:
            kept.append(ln)
    return kept
