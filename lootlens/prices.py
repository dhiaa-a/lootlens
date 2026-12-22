"""Price book backed by poe.ninja's public PoE2 economy API.

Two endpoint families (see https://poe.ninja/docs/api):
  * exchange overview  - stackable things (currency, essences, runes, omens...)
  * stash item overview - unique items and precursor tablets

All values are stored in Divine Orbs (poe.ninja's PoE2 primary currency) and
converted with `core.rates`. Responses are cached on disk and refreshed with
ETag conditional requests at most hourly - PoE2 data only updates about
hourly, and poe.ninja asks clients not to poll faster.
"""
from __future__ import annotations

import io
import json
import logging
import statistics
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path

import requests

log = logging.getLogger(__name__)

BASE = "https://poe.ninja/poe2/api"
USER_AGENT = "LootLens/0.2 (PoE2 loot price overlay)"
EXCHANGE_TYPES = [
    "Currency", "Fragments", "Abyss", "UncutGems", "LineageSupportGems", "Essences",
    "SoulCores", "Idols", "Runes", "Ritual", "Expedition", "Delirium", "Breach",
    "Verisium", "Forgemarks",
]
ITEM_TYPES = [
    "UniqueWeapons", "UniqueArmours", "UniqueAccessories", "UniqueFlasks", "UniqueCharms",
    "UniqueJewels", "UniqueSanctumRelics", "UniqueTablets", "PrecursorTablets",
]

# kinds of priced things
CURRENCY = "currency"  # stackable, priced per unit
UNIQUE = "unique"  # identified unique, priced by its name
UNIQUE_BASE = "unique_base"  # unidentified unique: label only shows the base type
BASE_ITEM = "base"  # e.g. precursor tablets, priced by base type


@dataclass(frozen=True)
class PriceEntry:
    name: str
    divine: float  # value of ONE unit in Divine Orbs
    category: str
    kind: str = CURRENCY
    volume: float = 0.0  # exchange volume (div) or listing count - confidence
    change_7d: float = 0.0  # percent
    candidates: tuple[tuple[str, float], ...] = ()  # UNIQUE_BASE: (unique name, divine)

    @property
    def min_divine(self) -> float:
        return min((v for _, v in self.candidates), default=self.divine)


@dataclass
class _Cache:
    etag: str = ""
    payload: dict = field(default_factory=dict)


class PriceBook:
    def __init__(self, cache_dir: Path, league: str = "auto") -> None:
        self.cache_dir = cache_dir
        self.cache_dir.mkdir(parents=True, exist_ok=True)
        self.requested_league = league
        self.league = league
        self.entries: dict[str, PriceEntry] = {}  # lowercase name -> entry
        self.rates: dict[str, float] = {"exalted": 1.0, "chaos": 1.0}
        self.updated_at: float = 0.0
        self.icons: dict[str, Path] = {}  # "divine"/"exalted"/"chaos" -> png
        self._lock = threading.Lock()
        self._session = requests.Session()
        self._session.headers["User-Agent"] = USER_AGENT

    # ------------------------------------------------------------------ fetch
    def resolve_league(self) -> str:
        if self.requested_league and self.requested_league != "auto":
            return self.requested_league
        r = self._session.get(f"{BASE}/data/index-state", timeout=15)
        r.raise_for_status()
        for lg in r.json()["economyLeagues"]:
            if not lg.get("hardcore"):
                return lg["name"]
        raise RuntimeError("no softcore economy league listed")

    def refresh(self, max_age_s: float = 3600, force: bool = False) -> bool:
        """Load prices from the disk cache or poe.ninja. Returns True on success."""
        cache = self.cache_dir / "prices.json"
        data = None
        if cache.exists():
            try:
                data = json.loads(cache.read_text(encoding="utf-8"))
                if data.get("version") != 2:
                    data = None
            except (OSError, json.JSONDecodeError):
                data = None
        fresh = data and time.time() - data["fetched_at"] < max_age_s and \
            self.requested_league in ("auto", data.get("league"))
        if data and (fresh and not force):
            self._load(data)
            return True
        try:
            data = self._fetch_all(data)
            cache.write_text(json.dumps(data), encoding="utf-8")
        except Exception as e:  # network down -> keep stale data
            log.warning("price fetch failed: %s", e)
            if data and not self.entries:
                self._load(data)
            return bool(self.entries)
        self._load(data)
        return True

    def _get(self, url: str, params: dict, old: dict | None) -> dict | None:
        headers = {"If-None-Match": old["etag"]} if old and old.get("etag") else {}
        r = self._session.get(url, params=params, headers=headers, timeout=20)
        if r.status_code == 304 and old:
            return old
        if r.status_code != 200:
            log.warning("poe.ninja %s %s -> HTTP %s", url.rsplit("/", 3)[-3], params.get("type"), r.status_code)
            return old
        return {"etag": r.headers.get("ETag", ""), "payload": r.json()}

    def _fetch_all(self, previous: dict | None) -> dict:
        league = self.resolve_league()
        prev = previous if previous and previous.get("league") == league else {"exchange": {}, "items": {}}
        out = {"version": 2, "league": league, "fetched_at": time.time(), "exchange": {}, "items": {}}
        for t in EXCHANGE_TYPES:
            res = self._get(f"{BASE}/economy/exchange/current/overview", {"league": league, "type": t},
                            prev["exchange"].get(t))
            if res:
                out["exchange"][t] = res
            time.sleep(0.2)
        for t in ITEM_TYPES:
            res = self._get(f"{BASE}/economy/stash/current/item/overview", {"league": league, "type": t},
                            prev["items"].get(t))
            if res:
                out["items"][t] = res
            time.sleep(0.2)
        log.info("prices for %s: %d exchange + %d item categories", league, len(out["exchange"]), len(out["items"]))
        self._fetch_icons(out)
        return out

    def _fetch_icons(self, data: dict) -> None:
        """Unit icons (webp on poe.ninja) converted to png for Qt."""
        try:
            from PIL import Image
            core = data["exchange"]["Currency"]["payload"]["core"]
            for it in core.get("items", []):
                dst = self.cache_dir / f"icon_{it['id']}.png"
                if dst.exists():
                    continue
                r = self._session.get(it["image"], timeout=15)
                if r.status_code == 200:
                    Image.open(io.BytesIO(r.content)).convert("RGBA").resize((32, 32)).save(dst)
        except Exception as e:
            log.info("icon fetch skipped: %s", e)

    # ------------------------------------------------------------------ parse
    def _load(self, data: dict) -> None:
        entries: dict[str, PriceEntry] = {}

        def put(e: PriceEntry) -> None:
            key = e.name.lower()
            old = entries.get(key)
            # Same name in several places: prefer currency, then the better-traded line.
            if old is None or (old.kind != CURRENCY and (e.kind == CURRENCY or e.volume > old.volume)):
                entries[key] = e

        rates = {}
        for cat, block in data["exchange"].items():
            p = block["payload"]
            if cat == "Currency":
                rates = p.get("core", {}).get("rates", {})
            names = {it["id"]: it["name"] for it in p.get("items", [])}
            for ln in p.get("lines", []):
                name = names.get(ln["id"])
                if name and ln.get("primaryValue") is not None:
                    put(PriceEntry(name, float(ln["primaryValue"]), cat, CURRENCY,
                                   float(ln.get("volumePrimaryValue") or 0),
                                   float((ln.get("sparkline") or {}).get("totalChange") or 0)))

        by_base: dict[str, list[tuple[str, float, float]]] = {}
        tablets: dict[str, list[float]] = {}
        for cat, block in data["items"].items():
            for ln in block["payload"].get("lines", []):
                if ln.get("primaryValue") is None or ln.get("corrupted"):
                    continue
                name, base, val = ln["name"], ln.get("baseType") or "", float(ln["primaryValue"])
                listings = float(ln.get("listingCount") or 0)
                if cat == "PrecursorTablets" or name == base:
                    tablets.setdefault(base, []).append(val)
                    continue
                put(PriceEntry(name, val, cat, UNIQUE, listings,
                               float((ln.get("sparkLine") or {}).get("totalChange") or 0)))
                by_base.setdefault(base, []).append((name, val, listings))
        for base, vals in tablets.items():
            put(PriceEntry(base, statistics.median(vals), "PrecursorTablets", BASE_ITEM, len(vals)))
        for base, uniques in by_base.items():
            # keep the most-listed line per unique name
            best: dict[str, tuple[float, float]] = {}
            for n, v, cnt in uniques:
                if n not in best or cnt > best[n][1]:
                    best[n] = (v, cnt)
            cands = tuple(sorted(((n, v) for n, (v, _) in best.items()), key=lambda x: -x[1]))
            key = base.lower()
            if key not in entries:  # a currency with the same name wins
                entries[key] = PriceEntry(base, cands[0][1], "Unique base", UNIQUE_BASE, 0, 0, cands)

        icons = {p.stem.removeprefix("icon_"): p for p in self.cache_dir.glob("icon_*.png")}
        with self._lock:
            self.entries = entries
            self.rates = {k: float(v) for k, v in rates.items()} or self.rates
            self.league = data["league"]
            self.updated_at = data["fetched_at"]
            self.icons = icons

    # ----------------------------------------------------------------- lookup
    def names(self) -> list[str]:
        with self._lock:
            return [e.name for e in self.entries.values()]

    def get(self, name: str) -> PriceEntry | None:
        with self._lock:
            return self.entries.get(name.lower())

    def to_exalted(self, divine: float) -> float:
        return divine * self.rates.get("exalted", 1.0)

    def exalted_value(self, name: str, qty: int = 1) -> float | None:
        e = self.get(name)
        return None if e is None else self.to_exalted(e.divine) * qty

    def format_ex(self, ex: float, unit: str = "exalted") -> str:
        """Human formatting: big values in divines, small ones in exalts/chaos."""
        num, u = self.format_parts(ex, unit)
        return f"{num} {u}"

    def format_parts(self, ex: float, unit: str = "exalted") -> tuple[str, str]:
        div_rate = self.rates.get("exalted", 0) or 0
        if unit == "divine" or (div_rate and ex >= div_rate):
            if not div_rate:
                return f"{ex:.0f}", "ex"
            d = ex / div_rate
            if d < 0.01:
                return "<0.01", "div"
            return (f"{d:.0f}" if d >= 100 else f"{d:.1f}" if d >= 10 else f"{d:.2f}"), "div"
        if unit == "chaos":
            chaos = ex / div_rate * self.rates.get("chaos", 0) if div_rate else 0
            return (f"{chaos:.0f}" if chaos >= 100 else f"{chaos:.1f}" if chaos >= 1 else f"{chaos:.2f}"), "c"
        if ex >= 100:
            return f"{ex:.0f}", "ex"
        if ex >= 10:
            return f"{ex:.1f}", "ex"
        if ex >= 0.1:
            return f"{ex:.2f}", "ex"
        return "<0.1", "ex"
