"""User configuration, stored as JSON in ~/.lootlens/config.json."""
from __future__ import annotations

import json
from dataclasses import asdict, dataclass, field
from pathlib import Path

APP_DIR = Path.home() / ".lootlens"

# Regions of the PoE2 client area (as fractions x0, y0, x1, y1) that hold HUD
# elements rather than ground labels. They are blanked before OCR so quest text,
# chat or the minimap can never be mistaken for loot.
DEFAULT_MASKS: list[list[float]] = [
    [0.00, 0.86, 1.00, 1.00],  # life/mana orbs, flasks, skill bar, XP bar
    [0.00, 0.66, 0.47, 0.86],  # chat lines (they wrap far right) + life/shield numbers
    [0.86, 0.72, 1.00, 0.86],  # mana/spirit numbers
    [0.84, 0.00, 1.00, 0.27],  # minimap
    [0.80, 0.27, 1.00, 0.47],  # quest tracker
    [0.00, 0.00, 0.16, 0.26],  # buffs, party frames
    [0.30, 0.00, 0.70, 0.11],  # zone name banner
]


UNITS = ["exalted", "chaos", "divine"]
MIN_SHOW_PRESETS = [(0.0, "ex"), (1.0, "ex"), (10.0, "ex"), (50.0, "ex"), (1.0, "div"), (5.0, "div"), (20.0, "div")]


def to_exalted(value: float, unit: str, rates: dict[str, float]) -> float:
    ex_per_div = rates.get("exalted", 1.0) or 1.0
    if unit == "div":
        return value * ex_per_div
    if unit == "c":
        return value * ex_per_div / (rates.get("chaos", 1.0) or 1.0)
    return value


def fmt_threshold(value: float, unit: str) -> str:
    if value <= 0:
        return "everything"
    return f"{value:g} {dict(ex='ex', c='chaos', div='div')[unit]}+"


@dataclass
class Config:
    league: str = "auto"  # "auto" = poe.ninja's current challenge league
    display_unit: str = "exalted"  # exalted | chaos | divine
    scan_interval_ms: int = 250  # OCR pass interval; badges move at follow_hz regardless
    follow_hz: float = 60.0
    lead_ms: float = 0.0  # badge look-ahead while moving (extra ms; negative = badge trails the label)
    min_match_score: float = 86.0
    min_show_value: float = 0.0  # hide badges worth less than this...
    min_show_unit: str = "ex"  # ...in this unit: ex | c | div
    highlight_ex: float = 30.0  # gold border at or above this value
    alert_ex: float = 150.0  # play a sound at or above this value
    alert_sound: bool = True
    show_unpriced_badges: bool = False
    show_hover_badges: bool = True  # price tooltips of items hovered in inventory/stash
    price_refresh_minutes: int = 60  # poe.ninja PoE2 data updates ~hourly
    window_title: str = "Path of Exile 2"
    client_log: str = ""  # path to Client.txt; empty = auto-detect
    hud_x: float = 0.012  # HUD panel position as fraction of the client area
    hud_y: float = 0.30
    require_focus: bool = True  # only scan while the game window is in the foreground
    exclude_from_capture: bool = True  # hides overlay from OCR (and from OBS)
    masks: list[list[float]] = field(default_factory=lambda: [m[:] for m in DEFAULT_MASKS])

    def min_show_ex(self, rates: dict[str, float]) -> float:
        return to_exalted(self.min_show_value, self.min_show_unit, rates)

    @classmethod
    def load(cls, path: Path | None = None) -> "Config":
        path = path or APP_DIR / "config.json"
        cfg = cls()
        if path.exists():
            try:
                data = json.loads(path.read_text(encoding="utf-8"))
                for k, v in data.items():
                    if hasattr(cfg, k):
                        setattr(cfg, k, v)
            except (OSError, json.JSONDecodeError):
                pass
        else:
            cfg.save(path)
        return cfg

    def save(self, path: Path | None = None) -> None:
        path = path or APP_DIR / "config.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(asdict(self), indent=2), encoding="utf-8")
