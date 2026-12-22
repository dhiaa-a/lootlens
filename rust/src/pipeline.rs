//! Frame -> OCR -> matched item detections. Synchronous and pure, so the same
//! code runs in the live scanner, the `--scan` command and the tests.

use std::time::Instant;

use crate::matcher::{Detection, ItemMatcher, Kind, normalize, ratio100};
use crate::ocr::{OcrLine, WindowsOcr, to_ocr_gray};
use crate::style::{Rarity, Style, label_style, rarity_from_color};

pub struct FrameResult {
    pub dets: Vec<Detection>,
    pub lines: Vec<OcrLine>,
    pub ocr_ms: f64,
    /// The currency exchange is open: nothing is priced.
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
        let gray = to_ocr_gray(bgra, w, h, &self.masks);
        let t0 = Instant::now();
        let band = 90.max(h / 8); // ~180 px at 1440p: a couple of label rows per band
        let lines = crate::matcher::join_split(self.ocr.recognize_bands(&gray, w, h, band, 24.max(band / 4)));
        let ocr_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let m = 6;
        let market = market_open(&lines);
        let panels = upgrade_panels(&lines);
        let dets = self
            .matcher
            .detect(&lines)
            .into_iter()
            // a label cut by the window edge reads as a different, shorter name
            .filter(|d| d.line.x > m && d.line.y > m && d.line.x + d.line.w < w - m && d.line.y + d.line.h < h - m)
            .filter(|d| !market && !in_upgrade_panel(&d.line, &panels, h))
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

/// Is the currency exchange open? Prices are already on screen there, so the overlay stays out of the way.
/// Any one of its fixed texts is enough: a tooltip or the item list can cover the others.
pub fn market_open(lines: &[OcrLine]) -> bool {
    let has = |what: &str, min: f64| lines.iter().any(|l| ratio100(&normalize(&l.text), what) >= min);
    has("currency exchange", 85.0) || has("market ratio", 85.0) || (has("i want", 95.0) && has("i have", 95.0))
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
        assert!(market_open(&[l("CURRENCY EXCHANGE"), l("Chaos Orb")]));
        assert!(market_open(&[l("G MARKET RATIO")]));
        assert!(market_open(&[l("I WANT"), l("I HAVE")]));
        assert!(!market_open(&[l("Currency in room"), l("I HAVE"), l("INVENTORY")]));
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
