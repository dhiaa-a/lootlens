"""Transparent, click-through, always-on-top overlay drawn over the PoE2 client.

It draws a price badge next to every recognised ground label and a small HUD
panel (session value, value per hour, gold, recent drops, last Ctrl+C check).
The window is excluded from screen capture, so the OCR never reads our own text.
"""
from __future__ import annotations

import ctypes
import logging
import os
import time
from ctypes import wintypes

from PySide6.QtCore import QPointF, QRect, QRectF, Qt, QTimer
from PySide6.QtGui import QColor, QFont, QFontMetrics, QLinearGradient, QPainter, QPainterPath, QPen, QPixmap
from PySide6.QtWidgets import QWidget

from . import win32
from .config import MIN_SHOW_PRESETS, UNITS, Config, fmt_threshold
from .prices import PriceBook
from .smooth import BadgeSmoother
from .scanner import ScanResult
from .tracker import Session, Track

TRACE = bool(os.environ.get("LOOTLENS_TRACE"))
trace = logging.getLogger("lootlens.trace")

HK_TOGGLE, HK_RESET, HK_SNAP, HK_UNIT, HK_MIN, HK_OPTIONS, HK_LEAD_DN, HK_LEAD_UP = 1, 2, 3, 4, 5, 6, 7, 8
GOLD = QColor(232, 184, 74)
GREY = QColor(120, 120, 130)
BG = QColor(10, 10, 14, 215)
WHITE = QColor(240, 236, 226)
DIM = QColor(165, 160, 150)
UP, DOWN = QColor(110, 210, 120), QColor(235, 95, 85)
UNIT_ICON = {"div": "divine", "ex": "exalted", "c": "chaos"}


def tier_color(ex: float, div_rate: float) -> QColor:
    """Value tiers, loosely following loot-filter conventions."""
    if div_rate and ex >= 10 * div_rate:
        return QColor(255, 106, 61)  # chase
    if div_rate and ex >= div_rate:
        return QColor(242, 184, 75)  # divine+
    if ex >= 50:
        return QColor(183, 125, 255)
    if ex >= 10:
        return QColor(87, 169, 255)
    if ex >= 1:
        return QColor(232, 228, 218)
    return QColor(138, 138, 138)


class Overlay(QWidget):
    def __init__(self, cfg: Config, prices: PriceBook, session: Session) -> None:
        super().__init__(None)
        self.cfg, self.prices, self.session = cfg, prices, session
        self.setWindowTitle("LootLens overlay")
        self.setWindowFlags(
            Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | Qt.Tool
            | Qt.WindowTransparentForInput | Qt.WindowDoesNotAcceptFocus
        )
        self.setAttribute(Qt.WA_TranslucentBackground)
        self.setAttribute(Qt.WA_ShowWithoutActivating)
        self.items: list = []  # FollowItems from the follower
        self.frame_t, self.vx, self.vy = 0.0, 0.0, 0.0  # follower frame time + camera velocity
        self.toast: tuple[str, float] | None = None
        self._smoother = BadgeSmoother()
        self.on_options = lambda: None
        self.on_config_changed = lambda: None
        # Repaint at display rate while the camera moves, extrapolating badge
        # positions with the camera velocity between follower ticks.
        self._anim = QTimer(self)
        self._anim.setTimerType(Qt.PreciseTimer)
        self._anim.timeout.connect(self._animate)
        self._anim.start(7)
        self._icons: dict[str, QPixmap] = {}
        self.rect_on_screen: tuple[int, int, int, int] | None = None
        self.status = "starting..."
        self.user_hidden = False
        self.zone: str | None = None
        self.clip_line: tuple[str, float] | None = None
        self.on_reset = lambda: None
        self.on_snapshot = lambda: None
        self.badge_font = QFont("Segoe UI", 11, QFont.Bold)
        self.badge_small = QFont("Segoe UI", 8, QFont.DemiBold)
        self.hud_font = QFont("Segoe UI", 10)
        self.hud_title = QFont("Segoe UI", 11, QFont.Bold)

    # ------------------------------------------------------------ window setup
    def init_native(self) -> int:
        hwnd = int(self.winId())
        win32.make_click_through(hwnd)
        if self.cfg.exclude_from_capture:
            win32.exclude_from_capture(hwnd, True)
        win32.register_hotkey(hwnd, HK_TOGGLE, win32.MOD_CONTROL | win32.MOD_ALT, ord("L"))
        win32.register_hotkey(hwnd, HK_RESET, win32.MOD_CONTROL | win32.MOD_ALT, ord("R"))
        win32.register_hotkey(hwnd, HK_SNAP, win32.MOD_CONTROL | win32.MOD_ALT, ord("S"))
        win32.register_hotkey(hwnd, HK_UNIT, win32.MOD_CONTROL | win32.MOD_ALT, ord("U"))
        win32.register_hotkey(hwnd, HK_MIN, win32.MOD_CONTROL | win32.MOD_ALT, ord("M"))
        win32.register_hotkey(hwnd, HK_OPTIONS, win32.MOD_CONTROL | win32.MOD_ALT, ord("O"))
        win32.register_hotkey(hwnd, HK_LEAD_DN, win32.MOD_CONTROL | win32.MOD_ALT, 0xDB)  # [
        win32.register_hotkey(hwnd, HK_LEAD_UP, win32.MOD_CONTROL | win32.MOD_ALT, 0xDD)  # ]
        return hwnd

    def nativeEvent(self, event_type, message):
        try:
            msg = wintypes.MSG.from_address(int(message))
            if msg.message == win32.WM_HOTKEY:
                if msg.wParam == HK_TOGGLE:
                    self.user_hidden = not self.user_hidden
                    self.update()
                elif msg.wParam == HK_RESET:
                    self.on_reset()
                elif msg.wParam == HK_SNAP:
                    self.on_snapshot()
                elif msg.wParam == HK_UNIT:
                    self.cycle_unit()
                elif msg.wParam == HK_MIN:
                    self.cycle_min_show()
                elif msg.wParam == HK_OPTIONS:
                    self.on_options()
                elif msg.wParam == HK_LEAD_DN:
                    self.adjust_lead(-4)
                elif msg.wParam == HK_LEAD_UP:
                    self.adjust_lead(+4)
                return True, 0
        except (ValueError, TypeError, ctypes.ArgumentError):
            pass
        return False, 0

    # ------------------------------------------------------------------ data
    def apply(self, res: ScanResult) -> None:
        self.status = res.status
        if res.zone:
            self.zone = res.zone
        if res.rect and res.rect != self.rect_on_screen:
            self.rect_on_screen = res.rect
            left, top, w, h = res.rect
            self.setGeometry(QRect(left, top, w, h))
        if not res.active:
            self.items = []
        want_visible = res.active and not self.user_hidden
        if want_visible and not self.isVisible():
            self.show()
            self.init_native()
        elif not want_visible and self.isVisible() and not res.active:
            self.hide()
        self.update()

    def set_items(self, frame) -> None:
        self.items, self.frame_t, self.vx, self.vy = frame.items, frame.t, frame.vx, frame.vy
        self.update()

    def _animate(self) -> None:
        moving = self.items and (abs(self.vx) > 3 or abs(self.vy) > 3)
        toast = self.toast and time.time() - self.toast[1] < 2.0
        if moving or toast or (self.toast and not toast):
            if self.toast and not toast:
                self.toast = None
            self.update()

    # ---------------------------------------------------------------- options
    def show_toast(self, text: str) -> None:
        self.toast = (text, time.time())
        self.update()

    def adjust_lead(self, delta_ms: float) -> None:
        self.cfg.lead_ms = max(-40.0, min(60.0, self.cfg.lead_ms + delta_ms))
        self.cfg.save()
        self.on_config_changed()
        self.show_toast(f"Badge lead {self.cfg.lead_ms:+.0f} ms  ([ less · ] more)")

    def cycle_unit(self) -> None:
        i = UNITS.index(self.cfg.display_unit) if self.cfg.display_unit in UNITS else 0
        self.cfg.display_unit = UNITS[(i + 1) % len(UNITS)]
        self.cfg.save()
        self.on_config_changed()
        self.show_toast(f"Prices in {self.cfg.display_unit.title()}")

    def cycle_min_show(self) -> None:
        cur = (self.cfg.min_show_value, self.cfg.min_show_unit)
        i = MIN_SHOW_PRESETS.index(cur) if cur in MIN_SHOW_PRESETS else -1
        self.cfg.min_show_value, self.cfg.min_show_unit = MIN_SHOW_PRESETS[(i + 1) % len(MIN_SHOW_PRESETS)]
        self.cfg.save()
        self.on_config_changed()
        self.show_toast(f"Showing {fmt_threshold(self.cfg.min_show_value, self.cfg.min_show_unit)}")

    def show_clipboard(self, text: str) -> None:
        self.clip_line = (text, time.time())
        self.update()

    # --------------------------------------------------------------- painting
    def paintEvent(self, _):
        if self.user_hidden:
            return
        p = QPainter(self)
        p.setRenderHint(QPainter.Antialiasing)
        now = time.perf_counter()
        self._smoother.latency = self.cfg.lead_ms / 1000.0
        disp = self._smoother.update(now, self.frame_t, self.vx, self.vy, self.items)
        if TRACE and self.items:
            it0 = self.items[0]
            trace.info("OP %.4f id=%d target=(%.1f,%.1f) disp=(%.1f,%.1f) v=(%.0f,%.0f) age=%.1fms", now, it0.id,
                       it0.x, it0.y, *disp[it0.id], self.vx, self.vy, (now - self.frame_t) * 1000)
        min_ex = self.cfg.min_show_ex(self.prices.rates)
        for it in self.items:
            pay = it.payload
            if not pay or pay.get("value_ex") is None or pay.get("max_ex", 0) < min_ex:
                continue
            if it.hover and not self.cfg.show_hover_badges:
                continue
            dx, dy = disp[it.id]
            self._badge(p, it, dx - it.x, dy - it.y)
        self._hud(p)
        self._toast(p)
        p.end()

    def _icon(self, unit: str) -> QPixmap | None:
        key = UNIT_ICON.get(unit)
        if key and key not in self._icons and key in self.prices.icons:
            self._icons[key] = QPixmap(str(self.prices.icons[key]))
        return self._icons.get(key) if key else None

    def _toast(self, p: QPainter) -> None:
        if not self.toast:
            return
        text, t0 = self.toast
        age = time.time() - t0
        alpha = 1.0 if age < 1.5 else max(0.0, 1 - (age - 1.5) / 0.5)
        f = QFont("Segoe UI", 16, QFont.Bold)
        fm = QFontMetrics(f)
        w, h = fm.horizontalAdvance(text) + 48, fm.height() + 20
        r = QRectF((self.width() - w) / 2, self.height() * 0.14, w, h)
        p.setOpacity(alpha)
        p.setPen(QPen(QColor(242, 184, 75, 200), 1.5))
        p.setBrush(QColor(12, 10, 8, 225))
        p.drawRoundedRect(r, 10, 10)
        p.setFont(f)
        p.setPen(QColor(242, 184, 75))
        p.drawText(r, Qt.AlignCenter, text)
        p.setOpacity(1.0)

    def _badge(self, p: QPainter, it, ox: float = 0.0, oy: float = 0.0) -> None:
        pay = it.payload
        div_rate = self.prices.rates.get("exalted", 0)
        unid = pay["kind"] == "unique_base"
        shown_ex = pay["max_ex"] if unid else pay["value_ex"]
        num, unit = self.prices.format_parts(shown_ex, self.cfg.display_unit)
        if unid:
            num = "≤ " + num
        elif pay.get("thin"):
            num = "~" + num
        sub = ""
        if unid:
            top = pay["candidates"][0][0]
            more = pay["n_candidates"] - 1
            sub = f"{top}" + (f" +{more} more" if more else "")
        elif pay.get("qty", 1) > 1:
            en, eu = self.prices.format_parts(pay["each_ex"], self.cfg.display_unit)
            sub = f"{pay['qty']}×  ·  {en} {eu} each"
        change = pay.get("change") or 0.0
        trend = f"{'▲' if change > 0 else '▼'}{abs(change):.0f}%" if abs(change) >= 10 else ""

        color = tier_color(shown_ex, div_rate)
        fm, fs = QFontMetrics(self.badge_font), QFontMetrics(self.badge_small)
        icon = self._icon(unit)
        ih = fm.ascent()
        main_w = fm.horizontalAdvance(num) + 4 + (ih if icon else fs.horizontalAdvance(unit))
        if trend:
            main_w += 6 + fs.horizontalAdvance(trend)
        sub_w = fs.horizontalAdvance(sub) if sub else 0
        pad_l, pad_r = 10, 8
        bw = max(main_w, sub_w) + pad_l + pad_r
        bh = fm.height() + 6 + (fs.height() if sub else 0)

        gap = max(14, it.h * 0.8)  # OCR box is tighter than the filter's label box
        lx, ly = it.x + ox, it.y + oy
        x = lx + it.w + gap
        if x + bw > self.width() - 4:
            x = lx - bw - gap
        y = ly + it.h / 2 - bh / 2
        r = QRectF(x, y, bw, bh)

        # body: dark glass with a tier-coloured edge and accent bar
        path = QPainterPath()
        path.addRoundedRect(r, 6, 6)
        grad = QLinearGradient(r.topLeft(), r.bottomLeft())
        grad.setColorAt(0, QColor(28, 24, 20, 235))
        grad.setColorAt(1, QColor(10, 9, 8, 235))
        p.fillPath(path, grad)
        edge = QColor(color)
        edge.setAlpha(230 if shown_ex >= self.cfg.highlight_ex else 120)
        p.setPen(QPen(edge, 2.0 if shown_ex >= self.cfg.highlight_ex else 1.0))
        p.drawPath(path)
        p.fillRect(QRectF(r.left() + 1.5, r.top() + 5, 3, r.height() - 10), color)
        if pay.get("hover"):
            p.setPen(QPen(QColor(255, 255, 255, 60), 1, Qt.DashLine))
            p.drawRoundedRect(r.adjusted(2, 2, -2, -2), 5, 5)

        # main line: value + unit icon + trend
        cx = r.left() + pad_l
        base = r.top() + 3 + fm.ascent()
        p.setFont(self.badge_font)
        p.setPen(color)
        p.drawText(QPointF(cx, base), num)
        cx += fm.horizontalAdvance(num) + 4
        if icon:
            p.drawPixmap(QRectF(cx, base - ih + 1, ih, ih), icon, QRectF(icon.rect()))
            cx += ih
        else:
            p.setFont(self.badge_small)
            p.setPen(DIM)
            p.drawText(QPointF(cx, base), unit)
            cx += fs.horizontalAdvance(unit)
        if trend:
            p.setFont(self.badge_small)
            p.setPen(UP if change > 0 else DOWN)
            p.drawText(QPointF(cx + 6, base), trend)
        if sub:
            p.setFont(self.badge_small)
            p.setPen(DIM)
            p.drawText(QPointF(r.left() + pad_l, base + 3 + fs.ascent()), sub)

    def _hud(self, p: QPainter) -> None:
        s, pb = self.session, self.prices
        x0, y0 = int(self.width() * self.cfg.hud_x), int(self.height() * self.cfg.hud_y)
        lines: list[tuple[str, QColor, QFont]] = [
            ("LootLens", GOLD, self.hud_title),
            (f"{pb.league} · 1 div = {pb.rates.get('exalted', 0):.0f} ex", DIM, self.hud_font),
            *([(f"Zone: {self.zone}", DIM, self.hud_font)] if self.zone else []),
            (f"Session  {pb.format_ex(s.total_ex, self.cfg.display_unit)}   "
             f"({pb.format_ex(s.per_hour(), self.cfg.display_unit)}/h)", WHITE, self.hud_font),
            (f"Drops {s.drops}   Gold {s.gold:,}", WHITE, self.hud_font),
        ]
        min_ex = self.cfg.min_show_ex(pb.rates)
        shown_feed = [ev for ev in s.feed if ev.name != "Gold" and (ev.value_ex or 0) >= min_ex][:7]
        for ev in shown_feed:
            val = pb.format_ex(ev.value_ex, self.cfg.display_unit) if ev.value_ex is not None else "?"
            hot = ev.value_ex is not None and ev.value_ex >= self.cfg.highlight_ex
            qty = f"{ev.qty}× " if ev.qty > 1 else ""
            lines.append((f"  {qty}{ev.name}  {val}", GOLD if hot else DIM, self.hud_font))
        if self.clip_line and time.time() - self.clip_line[1] < 12:
            lines.append((f"Ctrl+C: {self.clip_line[0]}", GOLD, self.hud_font))
        age = (time.time() - pb.updated_at) / 60 if pb.updated_at else 0
        lines.append((f"{self.status} · prices {age:.0f}m old", GREY, self.hud_font))
        lines.append((f"Showing {fmt_threshold(self.cfg.min_show_value, self.cfg.min_show_unit)} · "
                      f"in {self.cfg.display_unit}", DIM, self.hud_font))
        lines.append(("Ctrl+Alt+  U unit · M min · [ ] lead · O options · L hide", GREY, self.hud_font))

        width = 0
        heights = []
        for text, _, font in lines:
            fm = QFontMetrics(font)
            width = max(width, fm.horizontalAdvance(text))
            heights.append(fm.height() + 2)
        panel = QRectF(x0, y0, width + 20, sum(heights) + 12)
        p.setPen(QPen(QColor(232, 184, 74, 120), 1))
        p.setBrush(QColor(10, 10, 14, 185))
        p.drawRoundedRect(panel, 6, 6)
        y = y0 + 6
        for (text, color, font), lh in zip(lines, heights):
            p.setFont(font)
            p.setPen(color)
            p.drawText(QRectF(x0 + 10, y, width + 10, lh), Qt.AlignLeft | Qt.AlignVCenter, text)
            y += lh
