"""Parse the text PoE2 puts on the clipboard when the player presses Ctrl+C
over an item. We only read the clipboard; we never send key presses."""
from __future__ import annotations

import re
from dataclasses import dataclass

_STACK = re.compile(r"^Stack Size:\s*([\d,.\s]+)\s*/", re.IGNORECASE)


@dataclass(frozen=True)
class CopiedItem:
    item_class: str
    rarity: str
    name: str  # what poe.ninja prices: unique name, or the base/type line
    qty: int
    base: str = ""


def parse_item_text(text: str) -> CopiedItem | None:
    if not text or not text.lstrip().startswith("Item Class:"):
        return None
    lines = [ln.strip() for ln in text.replace("\r\n", "\n").split("\n")]
    item_class = lines[0].split(":", 1)[1].strip()
    rarity, header = "", []
    i = 1
    if i < len(lines) and lines[i].startswith("Rarity:"):
        rarity = lines[i].split(":", 1)[1].strip()
        i += 1
    while i < len(lines) and not lines[i].startswith("--------"):
        if lines[i]:
            header.append(lines[i])
        i += 1
    if not header:
        return None
    qty = 1
    for ln in lines[i:]:
        m = _STACK.match(ln)
        if m:
            digits = re.sub(r"\D", "", m.group(1))
            qty = int(digits) if digits else 1
            break
    # Rare/unique items show "<name>\n<base>"; currency shows a single line.
    base = header[-1]
    name = header[0] if rarity == "Unique" else base
    return CopiedItem(item_class, rarity, name, qty, base)
