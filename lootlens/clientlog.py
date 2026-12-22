"""Tail PoE2's Client.txt for zone changes (`[SCENE] Set Source [Area Name]`)."""
from __future__ import annotations

import os
import re
from pathlib import Path

_SCENE = re.compile(r"\[SCENE\] Set Source \[(.+?)\]")

CANDIDATES = [
    r"C:\Program Files (x86)\Steam\steamapps\common\Path of Exile 2\logs\Client.txt",
    r"C:\Program Files (x86)\Grinding Gear Games\Path of Exile 2\logs\Client.txt",
    r"C:\Program Files\Grinding Gear Games\Path of Exile 2\logs\Client.txt",
    r"D:\SteamLibrary\steamapps\common\Path of Exile 2\logs\Client.txt",
    r"E:\SteamLibrary\steamapps\common\Path of Exile 2\logs\Client.txt",
]


def find_client_log(override: str = "") -> Path | None:
    for p in ([override] if override else []) + CANDIDATES:
        if p and os.path.exists(p):
            return Path(p)
    return None


class ClientLogTail:
    def __init__(self, path: Path) -> None:
        self.path = path
        self._pos = path.stat().st_size  # only new lines matter
        self.zone: str | None = None

    def poll(self) -> list[str]:
        """Return zones entered since the last poll."""
        try:
            size = self.path.stat().st_size
            if size < self._pos:  # log rotated/truncated
                self._pos = 0
            if size == self._pos:
                return []
            with open(self.path, "rb") as f:
                f.seek(self._pos)
                chunk = f.read(size - self._pos)
            self._pos = size
        except OSError:
            return []
        zones = []
        for m in _SCENE.finditer(chunk.decode("utf-8", errors="replace")):
            name = m.group(1)
            if name != "(null)":
                zones.append(name)
                self.zone = name
        return zones
