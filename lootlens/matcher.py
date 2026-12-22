"""Turn noisy OCR lines into known item names, stack sizes and gold amounts."""
from __future__ import annotations

import re
from dataclasses import dataclass

from rapidfuzz import fuzz, process

from .ocr import OcrLine

_QTY_PREFIX = re.compile(r"^\s*(\d{1,4})\s*[xX×]\s*(.+)$")  # "3x Chaos Orb"
_QTY_SUFFIX = re.compile(r"^(.+?)\s*[xX×]\s*(\d{1,4})\s*$")  # "Chaos Orb x3"
_GOLD = re.compile(r"^\s*(\d[\dOoIlSsBAZz,.\s]{0,9})\s*g[o0]ld\W*$", re.IGNORECASE)
_DIGIT_FIX = str.maketrans({"O": "0", "o": "0", "I": "1", "l": "1", "S": "5", "s": "5",
                            "B": "8", "A": "4", "Z": "2", "z": "2"})
_STACK = re.compile(r"stack\s*size\s*[:;.]?\s*([\d,.]+)\s*/\s*([\d,.]+)", re.IGNORECASE)
_NON_WORD = re.compile(r"[^a-z0-9' ]+")
_SPACES = re.compile(r"\s+")


def normalize(text: str) -> str:
    t = text.lower().replace("’", "'").replace("`", "'")
    t = _NON_WORD.sub(" ", t)
    return _SPACES.sub(" ", t).strip()


@dataclass(frozen=True)
class Detection:
    name: str  # canonical item name, or "Gold"
    qty: int
    score: float
    line: OcrLine
    kind: str = "ground"  # ground | hover (inventory/stash tooltip)
    style: str = ""  # label colour class: unique | stier | other (set by pipeline)

    @property
    def is_gold(self) -> bool:
        return self.name == "Gold"


class ItemMatcher:
    def __init__(self, names: list[str], min_score: float = 86.0) -> None:
        self.min_score = min_score
        self._canon: dict[str, str] = {}
        for n in names:
            self._canon.setdefault(normalize(n), n)
        self._choices = list(self._canon.keys())

    def match_text(self, text: str) -> tuple[str, int, float] | None:
        """Return (canonical name, qty, score) for one OCR line, or None."""
        raw = text.strip()
        if len(raw) < 3:
            return None
        g = _GOLD.match(raw)
        if g:
            digits = re.sub(r"\D", "", g.group(1).translate(_DIGIT_FIX))
            if digits:
                return "Gold", int(digits), 100.0
        qty = 1
        m = _QTY_PREFIX.match(raw) or None
        if m:
            qty, raw = int(m.group(1)), m.group(2)
        else:
            m = _QTY_SUFFIX.match(raw)
            if m and not m.group(1).strip().lower().endswith("level"):
                raw, qty = m.group(1), int(m.group(2))
        norm = normalize(raw)
        if len(norm) < 4 or not self._choices:
            return None
        best = process.extractOne(norm, self._choices, scorer=fuzz.ratio, score_cutoff=self.min_score)
        if best is None:
            return None
        choice, score, _ = best
        # Guard against short garbage matching short names ("Orb" -> "Vaal Orb").
        if abs(len(choice) - len(norm)) > max(3, 0.25 * len(choice)):
            return None
        return self._canon[choice], max(1, qty), float(score)

    def detect(self, lines: list[OcrLine]) -> list[Detection]:
        """Match all lines and classify each match as a ground label or a hover
        tooltip (inventory/stash/ground hover). Tooltips are priced but never
        counted as drops."""
        stacks = []
        for ln in lines:
            s = _STACK.search(ln.text)
            if s:
                try:
                    stacks.append((ln, int(re.sub(r"\D", "", s.group(1)))))
                except ValueError:
                    pass
        out: list[Detection] = []
        for ln in lines:
            if _STACK.search(ln.text):
                continue
            r = self.match_text(ln.text)
            if r is None:
                continue
            name, qty, score = r
            kind = "ground"
            for st, n in stacks:
                below = 0 <= st.y - ln.y <= max(6 * ln.h, 160)
                aligned = abs(st.cx - ln.cx) <= max(st.w, ln.w, 200)
                if below and aligned:
                    kind, qty = "hover", max(1, n)
                    break
            if kind == "ground" and _looks_like_tooltip(ln, lines):
                kind = "hover"
            out.append(Detection(name, qty, score, ln, kind))
        return out


_PROPERTY = re.compile(r"[:：]|\b(requires|item level|level \d|right click|can be|socket|place into|"
                       r"stack size|quality|limited to|charges|reload|attacks? per)\b", re.IGNORECASE)


def _looks_like_tooltip(name: OcrLine, lines: list[OcrLine]) -> bool:
    """An item tooltip centres its property lines right under the name. Chat,
    quest text and neighbouring labels are not centred on it."""
    for ln in lines:
        if ln is name:
            continue
        dy = ln.cy - name.cy
        tol = 0.18 * max(name.w, ln.w) + 14  # tooltip text is centre-aligned
        if 0 < dy <= max(9 * name.h, 260) and abs(ln.cx - name.cx) <= tol:
            if _PROPERTY.search(ln.text) or len(ln.text) >= 30:
                return True
    return False
