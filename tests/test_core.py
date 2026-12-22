from __future__ import annotations

import time

import numpy as np
import pytest

from lootlens.clipboard import parse_item_text
from lootlens.matcher import Detection, ItemMatcher, normalize
from lootlens.ocr import OcrLine
from lootlens.prices import PriceBook
from lootlens.tracker import DropTracker, Session, DropEvent

NAMES = ["Divine Orb", "Exalted Orb", "Greater Exalted Orb", "Chaos Orb", "Orb of Alchemy",
         "Orb of Annulment", "Regal Orb", "Vaal Orb", "Essence of Electricity",
         "Uncut Skill Gem (Level 12)", "Kopec's Orb of Sacrifice", "Mirror of Kalandra"]


@pytest.fixture
def matcher():
    return ItemMatcher(NAMES, 86)


@pytest.fixture
def book(tmp_path):
    pb = PriceBook(tmp_path)
    items = [{"id": n.lower().replace(" ", "-"), "name": n} for n in NAMES]
    lines = [{"id": it["id"], "primaryValue": v, "volumePrimaryValue": 100}
             for it, v in zip(items, [1, 1 / 300, 0.02, 0.04, 0.004, 0.38, 0.003, 0.01, 0.026, 0.05, 0.1, 400])]
    uniques = [
        {"name": "Temporalis", "baseType": "Silk Robe", "primaryValue": 2000, "listingCount": 19},
        {"name": "Cloak of Flame", "baseType": "Silk Robe", "primaryValue": 0.05, "listingCount": 300},
        {"name": "Pragmatism", "baseType": "Ring", "primaryValue": 50, "listingCount": 1},
        {"name": "Pragmatism", "baseType": "Ring", "primaryValue": 34, "listingCount": 479},
        {"name": "Overseer Tablet", "baseType": "Overseer Tablet", "primaryValue": 2.5, "listingCount": 5},
        {"name": "Overseer Tablet", "baseType": "Overseer Tablet", "primaryValue": 1.5, "listingCount": 5},
        {"name": "Overseer Tablet", "baseType": "Overseer Tablet", "primaryValue": 0.5, "listingCount": 5},
    ]
    pb._load({"league": "Test", "fetched_at": time.time(),
              "exchange": {"Currency": {"payload": {"core": {"rates": {"exalted": 300, "chaos": 25}},
                                                    "items": items, "lines": lines}}},
              "items": {"UniqueArmours": {"payload": {"lines": uniques[:2]}},
                        "UniqueAccessories": {"payload": {"lines": uniques[2:4]}},
                        "PrecursorTablets": {"payload": {"lines": uniques[4:]}}}})
    return pb


# ---------------------------------------------------------------- matcher
@pytest.mark.parametrize("ocr,expect", [
    ("Divine Orb", ("Divine Orb", 1)),
    ("DIVINE ORB", ("Divine Orb", 1)),
    ("rb of Annulment", ("Orb of Annulment", 1)),      # first glyph lost
    ("Exalted 0rb", ("Exalted Orb", 1)),               # O read as zero
    ("3x Chaos Orb", ("Chaos Orb", 3)),
    ("12 x Orb of Alchemy", ("Orb of Alchemy", 12)),
    ("Chaos Orb x5", ("Chaos Orb", 5)),
    ("Kopec’s Orb of Sacrifice", ("Kopec's Orb of Sacrifice", 1)),
    ("Uncut Skill Gem Level 12", ("Uncut Skill Gem (Level 12)", 1)),
    ("2,481 Gold", ("Gold", 2481)),
    ("150 GOLD", ("Gold", 150)),
    ("2AS1 GOLD", ("Gold", 2451)),                     # A->4, S->5 digit confusions
])
def test_match_positive(matcher, ocr, expect):
    r = matcher.match_text(ocr)
    assert r is not None and (r[0], r[1]) == expect


@pytest.mark.parametrize("ocr", [
    "Orb", "Sapphire Ring", "WTS Divine Orb 10 each pls", "Search the Red Vale for Obelisks",
    "Life 118/118", "Waypoint", "Exalted", "",
])
def test_match_negative(matcher, ocr):
    assert matcher.match_text(ocr) is None


def test_exalted_vs_greater_exalted(matcher):
    assert matcher.match_text("Greater Exalted Orb")[0] == "Greater Exalted Orb"
    assert matcher.match_text("Exalted Orb")[0] == "Exalted Orb"


def test_hover_tooltip_detected(matcher):
    lines = [OcrLine("Exalted Orb", 1000, 300, 150, 28), OcrLine("Stack Size: 7/20", 980, 350, 190, 22),
             OcrLine("Divine Orb", 400, 700, 130, 28)]
    dets = {d.name: d for d in matcher.detect(lines)}
    assert dets["Exalted Orb"].kind == "hover" and dets["Exalted Orb"].qty == 7
    assert dets["Divine Orb"].kind == "ground"


def test_normalize():
    assert normalize("  Kopec’s   Orb-of Sacrifice! ") == "kopec's orb of sacrifice"


# --------------------------------------------------------------- clipboard
def test_clipboard_currency():
    text = ("Item Class: Stackable Currency\r\nRarity: Currency\r\nExalted Orb\r\n--------\r\n"
            "Stack Size: 3/20\r\n--------\r\nAugments a Rare item with a new random modifier\r\n")
    it = parse_item_text(text)
    assert it.name == "Exalted Orb" and it.qty == 3 and it.rarity == "Currency"


def test_clipboard_rare_uses_base_line():
    text = "Item Class: Rings\nRarity: Rare\nGale Loop\nSapphire Ring\n--------\nRequires: Level 40\n"
    it = parse_item_text(text)
    assert it.name == "Sapphire Ring" and it.qty == 1


def test_clipboard_ignores_other_text():
    assert parse_item_text("hello world") is None


# ------------------------------------------------------------------ prices
def test_price_conversion(book):
    assert book.exalted_value("Divine Orb") == pytest.approx(300)
    assert book.exalted_value("chaos orb", 3) == pytest.approx(36)
    assert book.exalted_value("Nope") is None
    assert book.format_ex(300) == "1.00 div"
    assert book.format_ex(450) == "1.50 div"
    assert book.format_ex(12.0) == "12.0 ex"
    assert book.format_ex(0.5) == "0.50 ex"
    assert book.format_ex(0.01) == "<0.1 ex"


# ----------------------------------------------------------------- tracker
def _det(name, x, y, qty=1, kind="ground"):
    return Detection(name, qty, 100.0, OcrLine(name, x, y, 120, 26), kind)


def test_tracker_counts_once_and_follows_camera():
    tr = DropTracker(frame_h=1440)
    t = 0.0
    assert tr.update([_det("Divine Orb", 500, 500)], t) == []          # candidate
    got = tr.update([_det("Divine Orb", 510, 505)], t + 0.4)           # confirmed
    assert [g.name for g in got] == ["Divine Orb"]
    # camera pans 200px: both labels shift together -> no new drop
    tr.update([_det("Divine Orb", 710, 505), _det("Exalted Orb", 300, 300)], t + 0.8)
    got = tr.update([_det("Divine Orb", 910, 505), _det("Exalted Orb", 500, 300)], t + 1.2)
    assert [g.name for g in got] == ["Exalted Orb"]


def test_tracker_single_frame_noise_is_not_a_drop():
    tr = DropTracker()
    assert tr.update([_det("Vaal Orb", 100, 100)], 0) == []
    assert tr.update([], 0.5) == []
    assert tr.update([], 3.0) == []
    assert tr.tracks == []


def test_tracker_occlusion_and_return():
    tr = DropTracker()
    tr.update([_det("Divine Orb", 500, 500)], 0)
    assert len(tr.update([_det("Divine Orb", 500, 500)], 0.4)) == 1
    tr.update([], 3.0)  # label hidden for a while -> track expires into a ghost
    assert tr.update([_det("Divine Orb", 505, 498)], 5.0) == []  # comes back: not recounted
    assert tr.update([_det("Divine Orb", 505, 498)], 5.4) == []


def test_two_identical_drops_are_two_events():
    tr = DropTracker()
    tr.update([_det("Exalted Orb", 300, 300), _det("Exalted Orb", 1200, 900)], 0)
    got = tr.update([_det("Exalted Orb", 300, 300), _det("Exalted Orb", 1200, 900)], 0.4)
    assert len(got) == 2


def test_hover_never_counts_as_drop():
    tr = DropTracker()
    tr.update([_det("Divine Orb", 500, 500, kind="hover")], 0)
    assert tr.update([_det("Divine Orb", 500, 500, kind="hover")], 0.4) == []


def test_session_totals():
    s = Session()
    s.add(DropEvent("Divine Orb", 1, 300.0, 0))
    s.add(DropEvent("Gold", 2481, None, 0))
    s.add(DropEvent("Exalted Orb", 2, 2.0, 0))
    assert s.drops == 2 and s.gold == 2481 and s.total_ex == pytest.approx(302)


def test_label_scrolls_off_screen_and_back_much_later():
    tr = DropTracker()
    anchor = lambda x: _det("Regal Orb", x, 700)  # another label lets us estimate camera motion
    tr.update([_det("Divine Orb", 1500, 500), anchor(800)], 0)
    assert len(tr.update([_det("Divine Orb", 1500, 500), anchor(800)], 0.4)) == 2
    t = 0.4
    # camera pans right in 40px steps: the Divine label leaves the screen (x > 2560)
    x_div, x_anchor = 1500, 800
    for _ in range(40):
        t += 0.45
        x_div -= -40
        x_anchor += 40
        dets = [anchor(x_anchor)] + ([_det("Divine Orb", x_div, 500)] if x_div < 2560 else [])
        tr.update(dets, t)
    # ...then pans back
    for _ in range(40):
        t += 0.45
        x_div -= 40
        x_anchor -= 40
        dets = [anchor(x_anchor)] + ([_det("Divine Orb", x_div, 500)] if x_div < 2560 else [])
        assert tr.update(dets, t) == []


def test_client_log_zone_tail(tmp_path):
    from lootlens.clientlog import ClientLogTail
    p = tmp_path / "Client.txt"
    p.write_text("2026/12/21 18:13:55 1 x [INFO Client 1] [SCENE] Set Source [Kingsmarch]\n", encoding="utf-8")
    tail = ClientLogTail(p)
    assert tail.poll() == []  # existing content is skipped
    with open(p, "a", encoding="utf-8") as f:
        f.write("2026/12/21 18:15:05 2 x [INFO Client 1] [SCENE] Set Source [(null)]\n")
        f.write("2026/12/21 18:15:05 3 x [INFO Client 1] [SCENE] Set Source [Kedge Bay]\n")
    assert tail.poll() == ["Kedge Bay"] and tail.zone == "Kedge Bay"


def test_shift_consensus_ignores_wrong_pairing():
    tr = DropTracker(frame_h=900)
    # two identical items plus two others; camera then jumps by (-45, -38)
    a = [("Exalted Orb", 300, 300), ("Exalted Orb", 420, 340), ("Divine Orb", 800, 500), ("Regal Orb", 600, 700)]
    tr.update([_det(n, x, y) for n, x, y in a], 0)
    tr.update([_det(n, x, y) for n, x, y in a], 0.4)
    moved = [_det(n, x - 45, y - 38) for n, x, y in a]
    assert tr.update(moved, 0.8) == []
    assert (round(tr.cam_x), round(tr.cam_y)) == (-45, -38)
    assert len(tr.tracks) == 4


def test_duplicate_reading_of_same_label_is_ignored():
    tr = DropTracker()
    tr.update([_det("Gold", 520, 676, qty=2481)], 0)
    tr.update([_det("Gold", 520, 676, qty=2481), _det("Gold", 521, 688, qty=2481)], 0.4)  # band-edge dup
    assert len(tr.tracks) == 1


def test_adjacent_identical_labels_are_two_drops():
    tr = DropTracker()
    pile = [_det("Chaos Orb", 600, 500), _det("Chaos Orb", 600, 542)]  # stacked label rows (26px text)
    tr.update(pile, 0)
    assert len(tr.update(pile, 0.4)) == 2


def test_band_dedupe():
    from lootlens.ocr import OcrLine, _dedupe
    a, b = OcrLine("2,481 Gold", 480, 668, 80, 16), OcrLine("2,481 Gold", 481, 680, 79, 15)
    c = OcrLine("Chaos Orb", 560, 529, 80, 26)
    assert len(_dedupe([a, b, c])) == 2


def test_unique_prices(book):
    from lootlens.prices import BASE_ITEM, UNIQUE, UNIQUE_BASE
    t = book.get("Temporalis")
    assert t.kind == UNIQUE and t.divine == 2000
    assert book.get("Pragmatism").divine == 34  # most-listed line wins over a 1-listing outlier
    robe = book.get("Silk Robe")
    assert robe.kind == UNIQUE_BASE and robe.divine == 2000 and robe.min_divine == 0.05
    assert [n for n, _ in robe.candidates] == ["Temporalis", "Cloak of Flame"]
    tab = book.get("Overseer Tablet")
    assert tab.kind == BASE_ITEM and tab.divine == 1.5  # median of listings
    assert book.get("Divine Orb").kind == "currency"


def test_tooltip_without_stack_size_is_hover(matcher):
    lines = [OcrLine("Vaal Orb", 1000, 300, 110, 26),
             OcrLine("Requires Level 40", 990, 360, 160, 20),
             OcrLine("Corrupts an item, modifying it unpredictably", 900, 400, 380, 20)]
    assert matcher.detect(lines)[0].kind == "hover"


def test_ground_pile_is_not_a_tooltip(matcher):
    lines = [OcrLine("Exalted Orb", 600, 400, 140, 26), OcrLine("Chaos Orb", 610, 442, 120, 26),
             OcrLine("Orb of Alchemy", 590, 484, 170, 26), OcrLine("Sapphire Ring", 600, 526, 150, 26)]
    assert all(d.kind == "ground" for d in matcher.detect(lines))


@pytest.mark.parametrize("bg,fg,expect", [
    ((188, 96, 37), (0, 0, 0), "unique"),        # NeverSink unique box
    ((0, 0, 0), (175, 96, 37), "unique"),        # default unique text
    ((255, 255, 255), (255, 0, 0), "stier"),     # NeverSink S tier
    ((0, 0, 0), (200, 200, 200), "other"),       # plain white label
    ((245, 139, 87), (0, 0, 0), "other"),        # NeverSink currency C tier
])
def test_label_style(bg, fg, expect):
    from lootlens.pipeline import label_style
    img = np.zeros((60, 300, 4), np.uint8)
    img[..., 3] = 255
    img[..., :3] = bg[::-1]
    for x in range(30, 250, 24):  # glyph-ish strokes
        img[22:40, x:x + 8, :3] = fg[::-1]
    assert label_style(img, 20, 15, 260, 30) == expect


def test_clipboard_unique_uses_name():
    text = "Item Class: Body Armours\nRarity: Unique\nTemporalis\nSilk Robe\n--------\nEnergy Shield: 250\n"
    it = parse_item_text(text)
    assert it.name == "Temporalis" and it.base == "Silk Robe"


def test_value_label_kinds(book):
    from lootlens.valuation import value_label
    assert value_label(book, "Silk Robe", 1, "other") is None           # white base: ignored
    unid = value_label(book, "Silk Robe", 1, "unique")
    assert unid["value_ex"] == pytest.approx(15) and unid["max_ex"] == pytest.approx(600000)
    assert unid["candidates"][0][0] == "Temporalis"
    assert value_label(book, "Temporalis", 1, "unique")["value_ex"] == pytest.approx(600000)
    assert value_label(book, "Temporalis", 1, "other") is None
    chaos = value_label(book, "Chaos Orb", 3, "other")
    assert chaos["value_ex"] == pytest.approx(36) and chaos["each_ex"] == pytest.approx(12)
    assert value_label(book, "Gold", 500, "other")["kind"] == "gold"
    assert value_label(book, "Nonexistent Thing", 1, "other") is None


def test_threshold_units():
    from lootlens.config import MIN_SHOW_PRESETS, Config, fmt_threshold, to_exalted
    rates = {"exalted": 300, "chaos": 25}
    assert to_exalted(1, "div", rates) == 300
    assert to_exalted(5, "c", rates) == 60
    assert to_exalted(7, "ex", rates) == 7
    c = Config(min_show_value=1, min_show_unit="div")
    assert c.min_show_ex(rates) == 300
    assert fmt_threshold(0, "ex") == "everything" and fmt_threshold(1, "div") == "1 div+"
    assert MIN_SHOW_PRESETS[0] == (0.0, "ex")


def test_chat_line_with_colon_does_not_turn_ground_label_into_tooltip(matcher):
    lines = [OcrLine("Vaal Orb", 1100, 700, 200, 30),
             OcrLine("$Trader: WTS Trial 8 points show currency in room", 60, 1006, 860, 22),
             OcrLine(":urrency in room", 450, 1030, 130, 20)]
    assert matcher.detect(lines)[0].kind == "ground"


def test_hover_flicker_does_not_split_the_track():
    tr = DropTracker()
    seq = ["hover", "hover", "ground", "hover", "ground", "hover", "hover"]
    ids = set()
    for i, k in enumerate(seq):
        tr.update([_det("Vaal Orb", 500, 500, qty=4 if k == "hover" else 1, kind=k)], i * 0.3)
        ids.update(t.id for t in tr.tracks)
    assert len(ids) == 1 and tr.tracks[0].kind == "hover" and tr.tracks[0].qty == 4
