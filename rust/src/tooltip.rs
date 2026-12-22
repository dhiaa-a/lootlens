//! Read an item tooltip (inventory / stash / ground hover) from OCR lines.
//!
//! PoE2 tooltips centre their text. An equipment tooltip contains an
//! "Item Level: N" line; the lines stacked around it with the same centre form
//! the tooltip. The first line is the header (name / base type) and its text
//! colour gives the rarity; magic-blue lines are the mods.

use regex::Regex;
use std::sync::LazyLock;

use crate::matcher::is_property_line;
use crate::ocr::OcrLine;
use crate::smart::{self, GearText};
use crate::style::{Rarity, Rgb, label_colors, rarity_from_color};
use crate::trade::{LookupQuery, TradeData};

static ILVL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)item\s*level\s*[:;.]?\s*(\d{1,3})").unwrap());

const MOD_BLUE: Rgb = [136.0, 136.0, 255.0];

#[derive(Clone, Debug)]
pub struct TooltipItem {
    pub base: String,
    pub rarity: Rarity,
    pub ilvl: Option<i32>,
    pub mods: Vec<(String, Vec<f64>)>, // (trade stat id, rolled numbers)
    pub unmatched_mods: usize,
    pub header: OcrLine,
    pub left: i32, // extent of the tooltip text
    pub right: i32,
    pub top: i32,
    pub bottom: i32,
    pub gear: Option<GearText>, // rare and unique items: everything readable, for smart pricing
}

fn is_blue(fg: Rgb) -> bool {
    let d = ((fg[0] - MOD_BLUE[0]).powi(2) + (fg[1] - MOD_BLUE[1]).powi(2) + (fg[2] - MOD_BLUE[2]).powi(2)).sqrt();
    d < 85.0
}

/// The first tooltip found (tests, or when the cursor position is unknown).
#[cfg(test)]
pub fn analyze(lines: &[OcrLine], bgra: &[u8], w: i32, h: i32, data: &TradeData) -> Option<TooltipItem> {
    analyze_all(lines, bgra, w, h, data).into_iter().next()
}

/// Every equipment tooltip on screen. The game shows two when you hover gear (the hovered item and
/// the one you have equipped), so callers must choose: see [`nearest`].
pub fn analyze_all(lines: &[OcrLine], bgra: &[u8], w: i32, h: i32, data: &TradeData) -> Vec<TooltipItem> {
    let mut tips: Vec<TooltipItem> = (0..lines.len()).filter(|&i| ILVL.is_match(&lines[i].text)).filter_map(|i| analyze_at(i, lines, bgra, w, h, data)).collect();
    // The item level is only printed while advanced descriptions are shown. Otherwise the class line
    // ("Boots") is the landmark; the modifiers have to be there too, or a ground label could pass.
    for i in (0..lines.len()).filter(|&i| is_class_line(&lines[i].text)) {
        let Some(t) = analyze_at(i, lines, bgra, w, h, data) else { continue };
        let known = tips.iter().any(|k| k.header.x == t.header.x && k.header.y == t.header.y);
        let modded = !t.mods.is_empty() || t.gear.as_ref().is_some_and(|g| !g.mods.is_empty());
        if !known && modded && t.header.y < lines[i].y {
            tips.push(t);
        }
    }
    tips
}

/// "BOOTS", "TWO HAND MACE", "EZOMYTE BODY ARMOUR": nothing but words that make up an item class.
fn is_class_line(text: &str) -> bool {
    const WORDS: &[&str] = &["ring", "amulet", "belt", "body", "armour", "helmet", "gloves", "boots", "quiver", "buckler", "focus", "shield", "jewel", "quarterstaff",
        "warstaff", "crossbow", "bow", "wand", "sceptre", "staff", "spear", "flail", "talisman", "dagger", "claw", "mace", "axe", "sword", "one", "two", "hand", "handed",
        "ezomyte", "maraketh", "vaal", "crest", "tower"];
    let t = crate::matcher::normalize(text);
    !text.contains(|c: char| c.is_ascii_digit() || c == ':') && !t.is_empty() && t.split(' ').all(|w| WORDS.contains(&w)) && smart::category(&t).is_some()
}

/// The tooltip belonging to the hovered item: the one whose panel is closest to the cursor.
pub fn nearest(mut tips: Vec<TooltipItem>, cursor: (f32, f32)) -> Option<TooltipItem> {
    let dist = |t: &TooltipItem| {
        let dx = (t.left as f32 - cursor.0).max(0.0).max(cursor.0 - t.right as f32);
        let dy = (t.top as f32 - cursor.1).max(0.0).max(cursor.1 - t.bottom as f32);
        dx.hypot(dy)
    };
    tips.sort_by(|a, b| dist(a).partial_cmp(&dist(b)).unwrap());
    tips.into_iter().next()
}

fn analyze_at(ai: usize, lines: &[OcrLine], bgra: &[u8], w: i32, h: i32, data: &TradeData) -> Option<TooltipItem> {
    let anchor = &lines[ai];
    let ilvl = ILVL.captures(&anchor.text).and_then(|c| c[1].parse().ok());

    // The lines that share the anchor's centre line, stacked without big gaps.
    let mut cand: Vec<&OcrLine> = lines.iter().filter(|l| (l.cx() - anchor.cx()).abs() <= 28.0 + 0.06 * l.w.max(anchor.w) as f32).collect();
    cand.sort_by_key(|l| l.y);
    let pos = cand.iter().position(|l| std::ptr::eq(*l, anchor))?;
    let max_gap = (3.5 * anchor.h as f32).max(40.0);
    let gap = |a: &OcrLine, b: &OcrLine| (b.y - (a.y + a.h)) as f32;
    let (mut lo, mut hi) = (pos, pos);
    while lo > 0 && gap(cand[lo - 1], cand[lo]) <= max_gap {
        lo -= 1;
    }
    while hi + 1 < cand.len() && gap(cand[hi], cand[hi + 1]) <= max_gap {
        hi += 1;
    }
    let chain = &cand[lo..=hi];

    // Header: the top line (rare/unique items put the base type on the second line).
    let mut base = None;
    let mut header = chain[0];
    for (i, l) in chain.iter().take(2).enumerate() {
        if let Some(b) = data.find_base(&l.text) {
            base = Some(b);
            header = chain[i];
            break;
        }
    }
    // a unique's name may contain the name of a base type; its own is on the line below, in the same colour
    if std::ptr::eq(header, chain[0]) && chain.len() > 1 {
        let unique = |l: &OcrLine| label_colors(bgra, w, h, l.x, l.y, l.w, l.h).is_some_and(|c| rarity_from_color(c.1) == Rarity::Unique);
        if let Some(b) = data.find_base(&chain[1].text).filter(|_| unique(chain[0]) && unique(chain[1])) {
            base = Some(b);
            header = chain[1];
        }
    }
    let base = base?;
    let (_, fg) = label_colors(bgra, w, h, header.x, header.y, header.w, header.h)?;
    let rarity = rarity_from_color(fg);

    let mut mods = Vec::new();
    let mut unmatched = 0;
    if rarity == Rarity::Magic {
        for l in chain.iter().skip_while(|l| !std::ptr::eq(**l, header)).skip(1) {
            if std::ptr::eq(*l, anchor) || is_property_line(&l.text) {
                continue;
            }
            let Some((_, lf)) = label_colors(bgra, w, h, l.x, l.y, l.w, l.h) else { continue };
            if !is_blue(lf) {
                continue;
            }
            match data.match_stat(&smart::clean_mod(&l.text)) {
                Some((def, nums, _)) => mods.push((def.id.clone(), nums)),
                None => unmatched += 1,
            }
        }
    }
    let mut gear = None;
    if matches!(rarity, Rarity::Rare | Rarity::Unique) {
        let (g, unread) = read_rare(chain, header, anchor, &base, rarity, ilvl, data, |l| label_colors(bgra, w, h, l.x, l.y, l.w, l.h).is_some_and(|c| is_blue(c.1)));
        unmatched = unread;
        gear = g;
    }
    Some(TooltipItem {
        gear, base, rarity, ilvl, mods, unmatched_mods: unmatched, header: header.clone(),
        left: chain.iter().map(|l| l.x).min()?, right: chain.iter().map(|l| l.x + l.w).max()?,
        top: chain.iter().map(|l| l.y).min()?, bottom: chain.iter().map(|l| l.y + l.h).max()?,
    })
}

/// A rare's or unique's tooltip: name, base type, class ("Boots"), properties ("Armour: 120"), then modifiers.
/// Returns what was read and how many modifier lines were not understood.
fn read_rare(chain: &[&OcrLine], header: &OcrLine, anchor: &OcrLine, base: &str, rarity: Rarity, ilvl: Option<i32>, data: &TradeData, blue: impl Fn(&OcrLine) -> bool) -> (Option<GearText>, usize) {
    let at = chain.iter().position(|l| std::ptr::eq(*l, header)).unwrap_or(0);
    let unique = rarity == Rarity::Unique;
    let mut g = GearText { base: base.into(), rarity: if unique { "Unique" } else { "Rare" }.into(), ilvl, name: if at > 0 { chain[0].text.clone() } else { String::new() }, ..Default::default() };
    let mut unread = 0;
    // "EZOMYTE BODY ARMOUR: ITEM LEVEL 80"
    if let Some(m) = ILVL.find(&anchor.text) {
        let class = anchor.text[..m.start()].trim_end_matches([':', ' ']);
        if smart::category(class).is_some() {
            g.class = class.to_string();
        }
    }
    if is_class_line(&anchor.text) {
        g.class = anchor.text.clone();
    }
    for l in chain[at + 1..].iter().filter(|l| !std::ptr::eq(**l, anchor)) {
        let t = smart::clean_mod(&l.text);
        let t = t.as_str();
        if g.class.is_empty() && !t.contains(|c: char| c.is_ascii_digit() || c == ':') && t.split(' ').count() <= 3 && smart::category(t).is_some() {
            g.class = t.to_string();
        } else if matches!(t.to_lowercase().as_str(), "corrupted" | "twice corrupted") {
            g.corrupted = true;
        } else if let Some((k, v)) = t.split_once(':') {
            let v = v.trim().to_string();
            if k.trim().eq_ignore_ascii_case("quality") {
                g.quality = v.chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0.0);
            } else {
                g.props.push((k.trim().to_string(), v));
            }
        } else if unique || data.match_stat(t).is_some() {
            // (uniques: `uniques::identify` knows what to look for, also in parts of a wrapped line)
            // the game prints small capitals, which OCR reports as capitals
            g.mods.push(if t.chars().any(|c| c.is_lowercase()) { t.to_string() } else { t.to_lowercase() });
        } else if blue(l) {
            unread += 1;
        }
    }
    if g.class.is_empty() {
        g.class = base.to_string(); // "Sapphire Ring", "Heavy Belt": the base type names its class
    }
    ((unique && at > 0 || !unique && smart::category(&g.class).is_some()).then_some(g), unread)
}

impl TooltipItem {
    /// Normal (base) and magic items are compared with listings of the same base; rares go through `gear`.
    pub fn query(&self, ilvl_window: i32) -> Option<LookupQuery> {
        let rarity = match self.rarity {
            Rarity::Normal => "normal",
            Rarity::Magic => "magic",
            _ => return None,
        };
        let stats: Vec<(String, Option<f64>)> = self.mods.iter().map(|(id, nums)| {
            // comparable items roll at least ~90% of this value (single-number mods only)
            let min = match nums.as_slice() {
                [v] if *v > 0.0 => Some((v * 0.9).floor().max(1.0)),
                _ => None,
            };
            (id.clone(), min)
        }).collect();
        // With recognised mods the mods define the comparison; otherwise bracket by item level.
        let use_ilvl = stats.is_empty();
        Some(LookupQuery {
            base: self.base.clone(), rarity,
            ilvl_min: self.ilvl.filter(|_| use_ilvl),
            ilvl_max: self.ilvl.filter(|_| use_ilvl && ilvl_window >= 0).map(|i| i + ilvl_window),
            stats,
        })
    }

    pub fn title(&self) -> String {
        let mut t = self.base.clone();
        if let Some(i) = self.ilvl {
            t += &format!(" · ilvl {i}");
        }
        if self.rarity == Rarity::Magic {
            t += &format!(" · magic, {} mod{}", self.mods.len(), if self.mods.len() == 1 { "" } else { "s" });
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trade::TradeData;
    use serde_json::json;

    fn data() -> TradeData {
        TradeData::from_json(
            &json!({"result": [{"id": "accessory", "entries": [{"type": "Heavy Belt"}, {"type": "Gold Ring"}]}]}),
            &json!({"result": [{"id": "explicit", "entries": [
                {"id": "explicit.stat_life", "text": "# to maximum Life", "type": "explicit"},
                {"id": "explicit.stat_fire", "text": "#% to Fire Resistance", "type": "explicit"}]},
                {"id": "implicit", "entries": [{"id": "implicit.stat_charm", "text": "Has # Charm Slots", "type": "implicit"}]}]}),
        )
    }

    /// Image with a dark background where each line's box carries glyph-like stripes in its colour.
    fn frame(lines: &[(OcrLine, [u8; 3])]) -> (Vec<u8>, i32, i32) {
        let (w, h) = (1000, 800);
        let mut img = vec![0u8; (w * h * 4) as usize];
        for p in img.chunks_exact_mut(4) {
            p[0] = 12;
            p[1] = 12;
            p[2] = 12;
            p[3] = 255;
        }
        for (l, c) in lines {
            for x in (l.x..l.x + l.w - 6).step_by(10) {
                for y in l.y + 3..l.y + l.h - 3 {
                    for xx in x..x + 5 {
                        let p = ((y * w + xx) * 4) as usize;
                        img[p] = c[2];
                        img[p + 1] = c[1];
                        img[p + 2] = c[0];
                    }
                }
            }
        }
        (img, w, h)
    }

    fn tooltip(header: &str, header_col: [u8; 3], mods: &[&str]) -> (Vec<OcrLine>, Vec<u8>, i32, i32) {
        // centre line at x=500, lines stacked with section gaps
        let mut y = 100;
        let mut spec: Vec<(OcrLine, [u8; 3])> = vec![];
        let mut add = |t: &str, col: [u8; 3], y: &mut i32, gap: i32| {
            let wd = 20 + t.len() as i32 * 9;
            spec.push((OcrLine::new(t, 500 - wd / 2, *y, wd, 22), col));
            *y += 22 + gap;
        };
        add(header, header_col, &mut y, 14);
        add("Requires: Level 40", [127, 127, 127], &mut y, 6);
        add("Item Level: 81", [127, 127, 127], &mut y, 14);
        for m in mods {
            add(m, [136, 136, 255], &mut y, 4);
        }
        let (img, w, h) = frame(&spec);
        (spec.into_iter().map(|s| s.0).collect(), img, w, h)
    }

    #[test]
    fn magic_item_with_mods() {
        let (lines, img, w, h) = tooltip("Sturdy Heavy Belt of the Whale", [136, 136, 255], &["+60 to maximum Life", "+31% to Fire Resistance"]);
        let t = analyze(&lines, &img, w, h, &data()).unwrap();
        assert_eq!((t.base.as_str(), t.rarity, t.ilvl), ("Heavy Belt", Rarity::Magic, Some(81)));
        assert_eq!(t.mods.len(), 2);
        assert_eq!(t.mods[0], ("explicit.stat_life".to_string(), vec![60.0]));
        let q = t.query(2).unwrap();
        assert_eq!(q.rarity, "magic");
        assert_eq!(q.stats, vec![("explicit.stat_life".to_string(), Some(54.0)), ("explicit.stat_fire".to_string(), Some(27.0))]);
        assert_eq!((q.ilvl_min, q.ilvl_max), (None, None)); // mods define the comparison
        assert_eq!(t.title(), "Heavy Belt · ilvl 81 · magic, 2 mods");
    }

    #[test]
    fn normal_base_uses_ilvl_bracket() {
        let (lines, img, w, h) = tooltip("Heavy Belt", [200, 200, 200], &["Has 2 Charm Slots"]);
        let t = analyze(&lines, &img, w, h, &data()).unwrap();
        assert_eq!((t.rarity, t.ilvl), (Rarity::Normal, Some(81)));
        assert!(t.mods.is_empty()); // implicit mods of a normal base don't matter
        let q = t.query(2).unwrap();
        assert_eq!((q.rarity, q.ilvl_min, q.ilvl_max), ("normal", Some(81), Some(83)));
        assert_eq!(t.query(-1).unwrap().ilvl_max, None);
    }

    #[test]
    fn rare_and_unique_are_not_looked_up() {
        let (lines, img, w, h) = tooltip("Heavy Belt", [255, 255, 119], &[]);
        let t = analyze(&lines, &img, w, h, &data()).unwrap();
        assert!(t.query(2).is_none() && t.gear.is_some());
        let (lines, img, w, h) = tooltip("Heavy Belt", [175, 96, 37], &[]);
        assert!(analyze(&lines, &img, w, h, &data()).unwrap().query(2).is_none());
    }

    #[test]
    fn rare_tooltip_is_read_for_smart_pricing() {
        const GREY: [u8; 3] = [127, 127, 127];
        const BLUE: [u8; 3] = [136, 136, 255];
        const YELLOW: [u8; 3] = [255, 255, 119];
        let spec: Vec<(OcrLine, [u8; 3])> = [("Gale Snare", YELLOW), ("Heavy Belt", YELLOW), ("Belt", GREY), ("QUALITY: +12%", GREY), ("Requires: Level 40", GREY), ("Item Level: 81", GREY),
            ("Has 2 Charm Slots", BLUE), ("+60(50-69) to maximum Life", BLUE), ("+31% to Fire Resistance", BLUE), ("+7 to Something Unreadable Here", BLUE)]
            .iter().enumerate().map(|(i, (t, c))| { let wd = 20 + t.len() as i32 * 9; (OcrLine::new(t, 500 - wd / 2, 100 + 30 * i as i32, wd, 22), *c) }).collect();
        let (img, w, h) = frame(&spec);
        let lines: Vec<OcrLine> = spec.into_iter().map(|s| s.0).collect();
        let t = analyze(&lines, &img, w, h, &data()).unwrap();
        let g = t.gear.unwrap();
        assert_eq!((g.name.as_str(), g.base.as_str(), g.class.as_str(), g.ilvl, g.quality), ("Gale Snare", "Heavy Belt", "Belt", Some(81), 12.0));
        assert_eq!((g.mods.len(), t.unmatched_mods), (3, 1), "{:?}", g.mods);
        assert!(g.same_as("rare|Heavy Belt|81|gale snore") && !g.same_as("rare|Heavy Belt|82|gale snare") && !g.same_as("rare|Heavy Belt|81|doom lash"));
    }

    #[test]
    fn rare_without_an_item_level_line() {
        const GREY: [u8; 3] = [127, 127, 127];
        const BLUE: [u8; 3] = [136, 136, 255];
        const YELLOW: [u8; 3] = [255, 255, 119];
        let read = |spec: &[(&str, [u8; 3])]| {
            let spec: Vec<(OcrLine, [u8; 3])> = spec.iter().enumerate().map(|(i, (t, c))| { let wd = 20 + t.len() as i32 * 9; (OcrLine::new(t, 500 - wd / 2, 100 + 30 * i as i32, wd, 22), *c) }).collect();
            let (img, w, h) = frame(&spec);
            let lines: Vec<OcrLine> = spec.into_iter().map(|s| s.0).collect();
            analyze_all(&lines, &img, w, h, &data())
        };
        let t = read(&[("Gale Snare", YELLOW), ("Heavy Belt", YELLOW), ("BELT", GREY), ("Requires: Level 40", GREY), ("+60 to maximum Life", BLUE)]);
        let g = t[0].gear.as_ref().unwrap();
        assert_eq!((t.len(), g.base.as_str(), g.class.as_str(), g.ilvl, g.mods.len()), (1, "Heavy Belt", "BELT", None, 1));
        // the same item with its level shown keeps its card
        assert!(g.same_as("rare|Heavy Belt|81|gale snare") && !g.same_as("rare|Heavy Belt|81|"));
        // labels on the ground
        assert!(read(&[("Gold Ring", YELLOW), ("Heavy Belt", YELLOW), ("Belt", GREY)]).is_empty());
    }

    #[test]
    fn two_tooltips_pick_the_one_under_the_cursor() {
        // gear hover: the hovered item (right) and the equipped comparison (left), each with its own Item Level line
        let (mut a, img_a, w, h) = tooltip("Heavy Belt", [200, 200, 200], &[]);
        let (b, _img_b, _, _) = tooltip("Gold Ring", [200, 200, 200], &[]);
        a.extend(b.into_iter().map(|mut l| { l.x += 380; l }));
        // paint the second panel's text too so colours can be read
        let mut img = img_a;
        for l in a.iter().filter(|l| l.x >= 380) {
            for x in (l.x..l.x + l.w - 6).step_by(10) {
                for y in l.y + 3..l.y + l.h - 3 {
                    for xx in x..x + 5 {
                        let p = ((y * w + xx) * 4) as usize;
                        if p + 3 < img.len() { img[p] = 200; img[p + 1] = 200; img[p + 2] = 200; }
                    }
                }
            }
        }
        let d = TradeData::from_json(&json!({"result": [{"id": "x", "entries": [{"type": "Heavy Belt"}, {"type": "Gold Ring"}]}]}), &json!({"result": []}));
        let tips = analyze_all(&a, &img, w, h, &d);
        assert_eq!(tips.len(), 2, "{tips:?}");
        assert_eq!(nearest(tips.clone(), (500.0, 150.0)).unwrap().base, "Heavy Belt"); // cursor on the left panel
        assert_eq!(nearest(tips, (880.0, 150.0)).unwrap().base, "Gold Ring"); // cursor on the right panel
    }

    #[test]
    fn not_a_tooltip() {
        let (mut lines, img, w, h) = tooltip("Heavy Belt", [200, 200, 200], &[]);
        lines.retain(|l| !l.text.starts_with("Item Level"));
        assert!(analyze(&lines, &img, w, h, &data()).is_none());
        // chat text with an item-level-like phrase far from any tooltip centre is its own cluster: no base -> None
        let chat = vec![OcrLine::new("Item Level: 81 selling", 20, 700, 300, 20)];
        assert!(analyze(&chat, &img, w, h, &data()).is_none());
    }

    #[test]
    fn unmatched_mods_are_counted() {
        let (lines, img, w, h) = tooltip("Heavy Belt of the Whale", [136, 136, 255], &["+60 to maximum Life", "+9 to Mystery Stat Nobody Knows"]);
        let t = analyze(&lines, &img, w, h, &data()).unwrap();
        assert_eq!((t.mods.len(), t.unmatched_mods), (1, 1));
    }
}
