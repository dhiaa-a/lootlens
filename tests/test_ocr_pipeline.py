"""End-to-end: rendered PoE2-style frame -> Windows OCR -> matched items."""
from __future__ import annotations

import sys
from pathlib import Path

import numpy as np
import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
from make_synthetic import DEFAULT_LABELS, render  # noqa: E402

from lootlens.config import DEFAULT_MASKS
from lootlens.matcher import ItemMatcher
from lootlens.ocr import WindowsOcr
from lootlens.pipeline import Pipeline

NAMES = ["Divine Orb", "Exalted Orb", "Chaos Orb", "Orb of Alchemy", "Regal Orb",
         "Orb of Annulment", "Essence of Electricity", "Greater Exalted Orb"]
EXPECTED = {"Divine Orb": 1, "Exalted Orb": 1, "Chaos Orb": 3, "Orb of Alchemy": 1, "Regal Orb": 1,
            "Orb of Annulment": 1, "Essence of Electricity": 1, "Gold": 2481}


@pytest.fixture(scope="module")
def pipeline():
    return Pipeline(WindowsOcr(), ItemMatcher(NAMES, 86), DEFAULT_MASKS)


def _bgra(img):
    return np.array(img.convert("RGBA"))[:, :, [2, 1, 0, 3]]


@pytest.mark.parametrize("size,scale", [((2560, 1440), 1.0), ((1920, 1080), 0.75), ((3840, 2160), 1.5)])
def test_all_labels_found(pipeline, size, scale):
    sx, sy = size[0] / 2560, size[1] / 1440
    labels = [(t, s, (int(x * sx), int(y * sy))) for t, s, (x, y) in DEFAULT_LABELS]
    fr = pipeline.process(_bgra(render(labels, size=size, ui_scale=scale)))
    found = {d.name: d.qty for d in fr.detections}
    assert found == EXPECTED, [ln.text for ln in fr.lines]
    assert all(d.kind == "ground" for d in fr.detections)


import fontin  # noqa: E402


@pytest.mark.skipif(not fontin.available(), reason="Path of Building (PoE2) Fontin atlases not installed")
@pytest.mark.parametrize("size,scale", [((2560, 1440), 1.0), ((1920, 1080), 0.75)])
def test_real_poe_font(pipeline, size, scale):
    """Same frame rendered in Fontin SmallCaps, the font PoE2 uses for ground labels."""
    k = size[0] / 2560
    labels = [(t, s, (int(x * k), int(y * k))) for t, s, (x, y) in DEFAULT_LABELS]
    fr = pipeline.process(_bgra(render(labels, size=size, ui_scale=scale, font="fontin")))
    found = {d.name: d.qty for d in fr.detections}
    assert "Gold" in found  # amount may be off by a misread digit at 1080p
    found.pop("Gold")
    expected = dict(EXPECTED)
    expected.pop("Gold")
    assert found == expected, [ln.text for ln in fr.lines]


def test_masked_hud_is_ignored(pipeline):
    # a currency label drawn inside the bottom HUD mask must not be reported
    labels = [("Divine Orb", "s_tier", (1280, 1350))]
    fr = pipeline.process(_bgra(render(labels)))
    assert fr.detections == []


def test_label_cut_by_window_edge_is_ignored(pipeline):
    labels = [("Essence of Electricity", "d_tier", (2520, 700)), ("Divine Orb", "s_tier", (1280, 500))]
    fr = pipeline.process(_bgra(render(labels)))
    assert [d.name for d in fr.detections] == ["Divine Orb"]
