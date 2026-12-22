"""Turn a matched label into what the overlay shows and what the session counts."""
from __future__ import annotations

from .prices import BASE_ITEM, CURRENCY, UNIQUE, UNIQUE_BASE, PriceBook


def value_label(prices: PriceBook, name: str, qty: int, style: str) -> dict | None:
    """Payload for one label, or None if it should be ignored.

    value_ex  - conservative value counted in session totals
    max_ex    - best case (unidentified uniques can be any unique of that base)
    """
    if name == "Gold":
        return {"name": name, "qty": qty, "kind": "gold", "value_ex": None}
    e = prices.get(name)
    if e is None:
        return None
    if e.kind == UNIQUE_BASE:
        # A plain "Silk Robe" is worthless: only unique-coloured labels count.
        if style not in ("unique", "stier"):
            return None
        cands = [(n, prices.to_exalted(v)) for n, v in e.candidates]
        lo, hi = min(v for _, v in cands), max(v for _, v in cands)
        return {"name": e.name, "qty": 1, "kind": UNIQUE_BASE, "value_ex": lo, "max_ex": hi,
                "candidates": cands[:3], "n_candidates": len(cands),
                "label": f"{e.name} (unique)", "change": 0.0}
    if e.kind == UNIQUE and style not in ("unique", "stier"):
        return None  # quest text / NPC names can collide with unique names
    each = prices.to_exalted(e.divine)
    qty = qty if e.kind == CURRENCY else 1
    return {"name": e.name, "qty": qty, "kind": e.kind, "value_ex": each * qty, "max_ex": each * qty,
            "each_ex": each, "label": e.name, "change": e.change_7d,
            "category": e.category, "thin": e.kind in (UNIQUE, BASE_ITEM) and e.volume < 5}
