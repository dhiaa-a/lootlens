//! Frame -> OCR -> matched item detections. Synchronous and pure, so the same
//! code runs in the live scanner, the `--scan` command and the tests.

use std::sync::LazyLock;
use std::time::Instant;

use regex::Regex;

use crate::matcher::{Detection, ItemMatcher, Kind, in_capitals, normalize, ratio100};
use crate::ocr::{OcrLine, WindowsOcr, to_ocr_gray};
use crate::style::{Rarity, Style, label_style, rarity_from_color};

pub struct FrameResult {
    pub dets: Vec<Detection>,
    pub lines: Vec<OcrLine>,
    pub ocr_ms: f64,
    /// The market or the currency exchange is open: nothing is priced.
    pub market: bool,
}

pub struct Pipeline {
    pub ocr: WindowsOcr,
    pub matcher: ItemMatcher,
    pub masks: Vec<[f32; 4]>,
}

impl Pipeline {
    pub fn new(ocr: WindowsOcr, matcher: ItemMatcher, masks: Vec<[f32; 4]>) -> Self {
        Self { ocr, matcher, masks }
    }

    /// OCR a BGRA frame and return the matched, style-classified detections.
    pub fn process(&self, bgra: &[u8], w: i32, h: i32) -> FrameResult {
        // Only the skill bar is blanked. The minimap, quest list, buffs and chat are read like everything else,
        // because tooltips are drawn over them; what they contain is just never loot on the ground.
        let (blank, hud): (Vec<[f32; 4]>, Vec<[f32; 4]>) = self.masks.iter().partition(|m| m[3] >= 0.999);
        let gray = to_ocr_gray(bgra, w, h, &blank);
        let t0 = Instant::now();
        let band = 90.max(h / 8); // ~180 px at 1440p: a couple of label rows per band
        let lines = crate::matcher::join_split(self.ocr.recognize_bands(&gray, w, h, band, 24.max(band / 4)));
        let m = 6;
        let market = market_open(&lines, w, h);
        let lines = if market { lines } else { self.closer_look(lines, &gray, w, h, &hud) };
        let ocr_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let panels = upgrade_panels(&lines);
        let dets = self
            .matcher
            .detect(&lines)
            .into_iter()
            .filter(|d| in_capitals(&d.line.text))
            // a label cut by the window edge reads as a different, shorter name
            .filter(|d| d.line.x > m && d.line.y > m && d.line.x + d.line.w < w - m && d.line.y + d.line.h < h - m)
            .filter(|d| d.kind == Kind::Hover || !in_hud(&d.line, &hud, w, h))
            .filter(|d| !market && !in_upgrade_panel(&d.line, &panels, h) && !is_price_tag(d, &lines, h) && !is_socketed(d, &lines, h))
            .map(|mut d| {
                d.style = label_style(bgra, w, h, d.line.x, d.line.y, d.line.w, d.line.h);
                // tooltip headers are brighter than the labels on the ground
                if d.kind == Kind::Hover && crate::style::label_colors(bgra, w, h, d.line.x, d.line.y, d.line.w, d.line.h).is_some_and(|c| rarity_from_color(c.1) == Rarity::Unique) {
                    d.style = Style::Unique;
                }
                d
            })
            .collect();
        FrameResult { dets, lines, ocr_ms, market }
    }

    /// At normal size "20X EXALTED ORB" is often read without its "20X", or as "OX". Enlarged it reads right, at
    /// about 3 ms per label, so only the doubtful ones get that.
    fn closer_look(&self, lines: Vec<OcrLine>, gray: &[u8], w: i32, h: i32, hud: &[[f32; 4]]) -> Vec<OcrLine> {
        const MOST: usize = 20; // per frame
        let pad = (60.0 * h as f32 / 1440.0) as i32;
        let mut looks = 0;
        let mut out = Vec::with_capacity(lines.len());
        for l in lines {
            if looks < MOST && !in_hud(&l, hud, w, h) && self.matcher.doubtful(&l) {
                looks += 1;
                let closer = self.ocr.read_closer(gray, w, h, &l, pad);
                out.extend(self.matcher.improve(l, closer));
            } else {
                out.push(l);
            }
        }
        crate::ocr::dedupe(out)
    }
}

/// Load an image file as a BGRA buffer.
pub fn load_bgra(path: &str) -> anyhow::Result<(Vec<u8>, i32, i32)> {
    let img = image::open(path)?.to_rgba8();
    let (w, h) = (img.width() as i32, img.height() as i32);
    let mut buf = img.into_raw();
    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2); // RGBA -> BGRA
    }
    Ok((buf, w, h))
}

/// Is the middle of this line inside one of the HUD areas (fractions of the frame)?
fn in_hud(l: &OcrLine, areas: &[[f32; 4]], w: i32, h: i32) -> bool {
    let (x, y) = (l.cx() / w as f32, l.cy() / h as f32);
    areas.iter().any(|m| x >= m[0] && x < m[2] && y >= m[1] && y < m[3])
}

/// The currency exchange's list of items to choose from, known by the column of categories on its left. Its
/// title is often behind a tooltip.
fn item_chooser(lines: &[OcrLine], h: i32) -> bool {
    const CATEGORIES: &[&str] = &["owned", "currency", "essences", "delirium", "breach", "abyss", "atziri's temple", "fragments", "runes", "ritual", "soul cores", "idols",
        "uncut gems", "expedition", "gems", "conquerors"];
    let column: Vec<&OcrLine> = lines.iter().filter(|l| CATEGORIES.contains(&normalize(&l.text).as_str())).collect();
    column.iter().any(|a| column.iter().filter(|b| (a.x - b.x).abs() <= 12 * h / 1440).count() >= 5)
}

/// Is the market (item search) or the currency exchange open? Prices are already on screen there, so the
/// overlay stays out of the way.
/// Any one of its fixed texts is enough: a tooltip or the item list can cover the others.
pub fn market_open(lines: &[OcrLine], w: i32, h: i32) -> bool {
    let has = |what: &str, min: f64| lines.iter().any(|l| ratio100(&normalize(&l.text), what) >= min);
    // the title of the left panel; its first word is often lost
    let title = lines.iter().any(|l| l.x + l.w < w / 3 && l.y < h / 9 && matches!(normalize(&l.text).as_str(), "the market" | "market"));
    title || item_chooser(lines, h) || has("negotiable price", 85.0) || has("currency exchange", 85.0) || has("market ratio", 85.0) || (has("i want", 95.0) && has("i have", 95.0))
}

/// The asking price at the bottom of a listed item's tooltip ("5x Divine Orb", then the gold fee) is not an
/// item. It has the item's modifiers right above it, on the same centre line.
fn is_price_tag(d: &Detection, lines: &[OcrLine], h: i32) -> bool {
    let s = h as f32 / 1440.0;
    let l = &d.line;
    d.kind == Kind::Ground && lines.iter().filter(|m| {
        let up = l.cy() - m.cy();
        (m.cx() - l.cx()).abs() < 60.0 * s && up > 10.0 * s && up < 330.0 * s && TOOLTIP_BODY.is_match(&m.text)
    }).count() >= 2
}
static TOOLTIP_BODY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\d+%|^\W*\+\d+.* to |\b(increased|corrupted|requires|item level|quality|evasion rating|energy shield)\b").unwrap());

/// The tooltip of a rune that already sits in the hovered item: its type follows the name directly, while one
/// that can be sold has its stack size there.
fn is_socketed(d: &Detection, lines: &[OcrLine], h: i32) -> bool {
    let s = h as f32 / 1440.0;
    d.kind == Kind::Hover && lines.iter().any(|m| {
        let down = m.cy() - d.line.cy();
        down > 10.0 * s && down < 66.0 * s && (m.cx() - d.line.cx()).abs() < 30.0 * s
            && matches!(normalize(&m.text).as_str(), "rune" | "soul core" | "idol" | "talisman")
    })
}

/// Panels of things in the world that currency can be spent on (essence monsters, strongboxes). The rewards
/// they name and the cost shown in a tooltip under them are not the player's items. Returns their (x centre, y).
pub fn upgrade_panels(lines: &[OcrLine]) -> Vec<(f32, f32)> {
    lines.iter().filter(|l| {
        let t = normalize(&l.text);
        t.contains("by powerful essence") || t.contains("of contained items") || (t.ends_with(" strongbox") && t.split(' ').count() <= 3)
    }).map(|l| (l.cx(), l.cy())).collect()
}

/// Everything in such a panel, and in the cost tooltip below it, is centred on the same line.
fn in_upgrade_panel(l: &OcrLine, panels: &[(f32, f32)], h: i32) -> bool {
    let s = h as f32 / 1440.0;
    panels.iter().any(|p| {
        let (dx, dy) = (l.cx() - p.0, l.cy() - p.1);
        dx.abs() < 40.0 * s && dy > -260.0 * s && dy < 560.0 * s
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::OcrLine;

    #[test]
    fn the_exchange_is_recognised() {
        let l = |t: &str| OcrLine::new(t, 679, 163, 313, 25);
        assert!(market_open(&[l("CURRENCY EXCHANGE"), l("Chaos Orb")], 2560, 1440));
        assert!(market_open(&[l("G MARKET RATIO")], 2560, 1440));
        assert!(market_open(&[l("I WANT"), l("I HAVE")], 2560, 1440));
        assert!(!market_open(&[l("Currency in room"), l("I HAVE"), l("INVENTORY")], 2560, 1440));
        assert!(market_open(&[OcrLine::new("MARKET", 414, 82, 122, 23)], 2560, 1440));
        assert!(!market_open(&[OcrLine::new("MARKET", 1414, 582, 122, 23)], 2560, 1440)); // a label in town
    }

    fn det(name: &str, x: i32, y: i32, w: i32, kind: Kind) -> Detection {
        Detection { name: name.into(), qty: 1, score: 100.0, line: OcrLine::new(name, x, y, w, 19), kind, style: Style::Other }
    }

    #[test]
    fn the_exchanges_list_of_items_is_known_without_its_title() {
        // seen live: a tooltip lay over the title, and every item in the list got a price
        let words = ["OWNED", "CURRENCY", "ESSENCES", "DELIRIUM", "ATZIRI'S TEMPLE", "SOUL CORES", "UNCUT GEMS"];
        let column: Vec<OcrLine> = words.iter().enumerate().map(|(i, t)| OcrLine::new(t, 268 + (i as i32 % 3), 266 + 54 * i as i32, 100, 18)).collect();
        assert!(market_open(&column, 2560, 1440));
        let scattered: Vec<OcrLine> = words.iter().enumerate().map(|(i, t)| OcrLine::new(t, 268 + 90 * i as i32, 266 + 54 * i as i32, 100, 18)).collect();
        assert!(!market_open(&scattered, 2560, 1440));
    }

    #[test]
    fn the_asking_price_of_a_listed_item_is_not_an_item() {
        // two real merchant tooltips
        let vest = [OcrLine::new("100% INCREASED EVASION RATING WHEN ON FULL LIFE", 675, 326, 575, 18), OcrLine::new("CORRUPTED", 901, 367, 122, 17)];
        assert!(is_price_tag(&det("Divine Orb", 863, 458, 200, Kind::Ground), &vest, 1440));
        let boots = [OcrLine::new("+36% TO COLD RESISTANCE", 346, 476, 279, 19), OcrLine::new("+13% TO COLD AND CHAOS RESISTANCES", 277, 505, 419, 19)];
        assert!(is_price_tag(&det("Divine Orb", 465, 555, 122, Kind::Ground), &boots, 1440));
        // a pile of drops stays a pile of drops
        let pile = [OcrLine::new("14X BREACH SPLINTER", 863, 400, 200, 19), OcrLine::new("WAYSTONE (TIER 15)", 863, 360, 200, 19)];
        assert!(!is_price_tag(&det("Divine Orb", 863, 458, 200, Kind::Ground), &pile, 1440));
    }

    #[test]
    fn a_rune_inside_the_hovered_item_is_not_priced() {
        let d = det("Greater Desert Rune", 1059, 287, 288, Kind::Hover);
        assert!(is_socketed(&d, &[OcrLine::new("RUNE", 1177, 338, 56, 17)], 1440));
        // the same tooltip for one in the stash
        assert!(!is_socketed(&d, &[OcrLine::new("STACK SIZE: 2/10", 1118, 342, 171, 23), OcrLine::new("RUNE", 1177, 371, 56, 17)], 1440));
    }

    #[test]
    fn hud_areas_hide_labels_only_inside_them() {
        let quests = [[0.8, 0.27, 1.0, 0.47]];
        assert!(in_hud(&OcrLine::new("Divine Orb", 2200, 500, 200, 20), &quests, 2560, 1440));
        assert!(!in_hud(&OcrLine::new("Divine Orb", 1900, 500, 200, 20), &quests, 2560, 1440));
    }

    #[test]
    fn upgrade_costs_and_rewards_are_not_items() {
        // positions as read from the recorded frames
        let essence = upgrade_panels(&[OcrLine::new("THE MONSTER IS /MPR/SONED BY POWERFUL ESSENCES.", 801, 547, 563, 18)]);
        let hit = |t: &str, x, y, w, p: &[(f32, f32)]| in_upgrade_panel(&OcrLine::new(t, x, y, w, 20), p, 1440);
        assert!(hit("PERFECT ESSENCE OF THE BODY", 902, 458, 320, &essence));
        assert!(hit("EXALTED ORB", 1002, 650, 161, &essence));
        let bx = upgrade_panels(&[OcrLine::new("ORNATE STRONGBOX", 1002, 222, 262, 22)]);
        assert!(hit("EXALTED ORB", 1053, 568, 161, &bx));
        assert!(!hit("EXALTED ORB", 1400, 568, 161, &bx)); // a drop next to it
        // a tablet that merely mentions strongboxes
        assert!(upgrade_panels(&[OcrLine::new("MAP CONTAINS AN ADDITIONAL STRONGBOX", 1711, 755, 461, 18)]).is_empty());
    }
}
