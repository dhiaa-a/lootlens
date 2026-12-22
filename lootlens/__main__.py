"""LootLens - PoE2 dropped-loot price overlay.

    python -m lootlens            run the overlay against Path of Exile 2
    python -m lootlens --demo     run against a fake PoE2 window (no game needed)
    python -m lootlens --scan IMG run the OCR pipeline once on a screenshot and print results
"""
from __future__ import annotations

import argparse
import csv
import logging
import os
import sys
import threading
import time

from .config import APP_DIR, Config


def _setup_logging() -> None:
    APP_DIR.mkdir(parents=True, exist_ok=True)
    tr = logging.getLogger("lootlens.trace")  # motion trace (LOOTLENS_TRACE=1) goes to its own file
    tr.propagate = False
    th = logging.FileHandler(APP_DIR / "trace.log", mode="w", encoding="utf-8")
    th.setFormatter(logging.Formatter("%(message)s"))
    tr.addHandler(th)
    tr.setLevel(logging.INFO)
    logging.basicConfig(
        level=logging.INFO,
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
        handlers=[logging.FileHandler(APP_DIR / "lootlens.log", encoding="utf-8"),
                  logging.StreamHandler(sys.stdout)],
    )


def scan_image(path: str, cfg: Config) -> int:
    import numpy as np
    from PIL import Image

    from .matcher import ItemMatcher
    from .ocr import WindowsOcr
    from .pipeline import Pipeline
    from .prices import PriceBook

    prices = PriceBook(APP_DIR / "cache", cfg.league)
    prices.refresh(cfg.price_refresh_minutes * 60)
    img = Image.open(path).convert("RGBA")
    bgra = np.array(img)[:, :, [2, 1, 0, 3]]
    pipe = Pipeline(WindowsOcr(), ItemMatcher(prices.names(), cfg.min_match_score), cfg.masks)
    fr = pipe.process(bgra)
    print(f"{len(fr.lines)} OCR lines in {fr.ocr_ms:.0f} ms; league {prices.league}; 1 div = {prices.rates.get('exalted')} ex")
    for d in fr.detections:
        v = prices.exalted_value(d.name, d.qty) if d.name != "Gold" else None
        val = prices.format_ex(v) if v is not None else "-"
        print(f"  [{d.kind:6}] {d.qty:>5} x {d.name:<28} score {d.score:5.1f}  {val:>12}  "
              f"@({d.line.x},{d.line.y})  ocr={d.line.text!r}")
    return 0


def run_overlay(cfg: Config, demo: bool) -> int:
    os.environ.setdefault("QT_ENABLE_HIGHDPI_SCALING", "0")  # 1 Qt px == 1 screen px
    from . import win32
    win32.set_dpi_aware()
    from PySide6.QtCore import QTimer
    from PySide6.QtWidgets import QApplication

    from .clipboard import parse_item_text
    from .follower import Follower
    from .overlay import Overlay
    from .prices import PriceBook
    from .scanner import Scanner
    from .tracker import Session

    app = QApplication(sys.argv)
    app.setQuitOnLastWindowClosed(False)
    log = logging.getLogger("lootlens")

    prices = PriceBook(APP_DIR / "cache", cfg.league)
    if not prices.refresh(cfg.price_refresh_minutes * 60):
        log.error("could not load prices from poe.ninja and no cache exists")
    log.info("prices: %s, %d items, 1 div = %s ex", prices.league, len(prices.entries), prices.rates.get("exalted"))

    def refresh_loop():
        while True:
            time.sleep(cfg.price_refresh_minutes * 60)
            prices.refresh(cfg.price_refresh_minutes * 60, force=True)

    threading.Thread(target=refresh_loop, daemon=True).start()

    demo_win = None
    if demo:
        from .demo import DEMO_TITLE, DemoWindow
        cfg.window_title = DEMO_TITLE
        cfg.masks = []  # the fake window has no HUD
        cfg.require_focus = False
        cfg.alert_sound = False
        demo_win = DemoWindow()
        screens = app.screens()
        target = next((s for s in screens if s != app.primaryScreen()), app.primaryScreen())
        g = target.geometry()
        demo_win.move(g.x() + 40, g.y() + 40)
        demo_win.resize(min(1600, g.width() - 80), min(900, g.height() - 120))
        demo_win.show()
        demo_win.destroyed.connect(app.quit)

    session = Session()
    overlay = Overlay(cfg, prices, session)
    own = {int(overlay.winId())}
    follower = Follower(hz=cfg.follow_hz)
    scanner = Scanner(cfg, prices, own, follower)
    follower.moved.connect(overlay.set_items)

    log_path = APP_DIR / "drops.csv"
    new_file = not log_path.exists()
    drop_log = open(log_path, "a", newline="", encoding="utf-8")
    writer = csv.writer(drop_log)
    if new_file:
        writer.writerow(["time", "league", "item", "qty", "value_ex", "value_div"])

    def on_result(res):
        for ev in res.events:
            session.add(ev)
            div = ev.value_ex / prices.rates["exalted"] if ev.value_ex and prices.rates.get("exalted") else ""
            writer.writerow([time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(ev.at)), prices.league,
                             ev.name, ev.qty, f"{ev.value_ex:.3f}" if ev.value_ex is not None else "", div])
            drop_log.flush()
            if cfg.alert_sound and ev.value_ex is not None and ev.value_ex >= cfg.alert_ex:
                win32.beep()
        overlay.apply(res)

    def on_reset():
        session.__init__()
        scanner.request_reset()
        overlay.update()

    overlay.on_reset = on_reset

    from .options import OptionsWindow
    options = OptionsWindow(cfg, lambda: (overlay.update()))
    own.add(int(options.winId()))  # editing options keeps the overlay "in game"
    overlay.on_options = options.open
    overlay.on_config_changed = lambda: options.load() if options.isVisible() else None
    overlay.on_snapshot = scanner.request_snapshot
    scanner.result.connect(on_result)

    clip = app.clipboard()

    def on_clip():
        item = parse_item_text(clip.text())
        if item is None:
            return
        v = prices.exalted_value(item.name, item.qty)
        if v is None and item.rarity == "Unique" and item.base:
            e = prices.get(item.base)
            if e is not None and e.candidates:
                hi = prices.format_ex(prices.to_exalted(e.divine), cfg.display_unit)
                overlay.show_clipboard(f"{item.base} (unique, unidentified) up to {hi}")
                return
        if v is None:
            overlay.show_clipboard(f"{item.name}: no poe.ninja price")
        else:
            each = prices.format_ex(v / item.qty, cfg.display_unit)
            total = prices.format_ex(v, cfg.display_unit)
            overlay.show_clipboard(f"{item.qty}× {item.name} = {total}" + (f" ({each} ea)" if item.qty > 1 else ""))

    clip.dataChanged.connect(on_clip)
    scanner.start()
    follower.start()

    if demo_win is not None:
        # In demo mode, quit when the fake game window is closed.
        def check_demo():
            if not demo_win.isVisible():
                app.quit()
        t = QTimer()
        t.timeout.connect(check_demo)
        t.start(500)

    code = app.exec()
    scanner.stop()
    follower.stop()
    scanner.wait(3000)
    follower.wait(1000)
    drop_log.close()
    return code


def main() -> int:
    ap = argparse.ArgumentParser(prog="lootlens", description="PoE2 dropped-loot price overlay")
    ap.add_argument("--demo", action="store_true", help="run against a fake PoE2 window")
    ap.add_argument("--scan", metavar="IMAGE", help="run OCR+pricing once on a screenshot")
    ap.add_argument("--league", help="override league name (default: auto)")
    ap.add_argument("--no-exclude", action="store_true",
                    help="let screenshots/OBS see the overlay (OCR may then read it)")
    args = ap.parse_args()
    _setup_logging()
    cfg = Config.load()
    if args.league:
        cfg.league = args.league
    if args.no_exclude:
        cfg.exclude_from_capture = False
    if args.scan:
        return scan_image(args.scan, cfg)
    return run_overlay(cfg, args.demo)


if __name__ == "__main__":
    sys.exit(main())
