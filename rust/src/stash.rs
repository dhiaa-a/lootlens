//! Stash and inventory item recognition (for the value borders).
//!
//! * Layout: both panels are plain 12-column grids of 70 px cells at 1440p
//!   (stash 12x12 anchored top-left, inventory 12x5 anchored top-right); the UI scales with the
//!   screen height. Measured on real PoE2 frames.
//! * A panel counts as open when its grid lines are visible at the predicted positions
//!   (very clean signal: 6.7-18.7 when open, <= 1.1 when closed).
//! * Each non-empty cell is matched against poe.ninja's icon art (same art as the game, but the
//!   game's lighting/colour grading differs, so matches are approximate). Look-alike families
//!   ("Greater X Rune") tie: we then take the *lowest* price among the near-ties, so a border only
//!   appears when every plausible reading is valuable.

use image::imageops::{FilterType, resize};
use image::{RgbImage, RgbaImage};

use crate::digits::{self, Count};

pub const REF_H: f32 = 1440.0;
const CROP: usize = 28; // cells are reduced to 28x28, the central 22x22 is compared
const IN: usize = 22;
pub const DIM: usize = IN * IN * 3;
const GRID_BG: [u8; 3] = [7, 7, 9]; // empty cell colour icons are composited on

pub const MIN_SCORE: f32 = 0.80; // below this the icon is not one we know
pub const TIE: f32 = 0.03; // candidates within this of the best are "the same icon" for pricing
/// Measured on 42 frames: open panels score 14 and up (8 under a tooltip), scenery up to 5.7.
pub const GRID_OPEN: f32 = 6.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    pub x: f32,
    pub y: f32,
    pub cell: f32,
    pub cols: usize,
    pub rows: usize,
}

/// [stash, inventory] for a frame of the given size.
pub fn layout(w: i32, h: i32) -> [Grid; 2] {
    let s = h as f32 / REF_H;
    [
        Grid { x: 22.0 * s, y: 168.0 * s, cell: 70.0 * s, cols: 12, rows: 12 },
        Grid { x: w as f32 - (2560.0 - 1695.0) * s, y: 787.0 * s, cell: 70.0 * s, cols: 12, rows: 5 },
    ]
}

fn luma(bgra: &[u8], w: i32, x: i32, y: i32) -> f32 {
    let p = ((y * w + x) * 4) as usize;
    (0.114 * bgra[p] as f32) + (0.587 * bgra[p + 1] as f32) + (0.299 * bgra[p + 2] as f32)
}

/// How much brighter the interior grid lines are than their surroundings (higher = grid visible).
/// A tolerant statistic (70th percentile of the per-line gains) so a tooltip over part of a
/// panel does not hide it.
pub fn grid_score(bgra: &[u8], w: i32, h: i32, g: &Grid) -> f32 {
    let (x0, y0) = (g.x.round() as i32, g.y.round() as i32);
    let (gw, gh) = ((g.cell * g.cols as f32) as i32, (g.cell * g.rows as f32) as i32);
    if x0 < 6 || y0 < 6 || x0 + gw + 6 >= w || y0 + gh + 6 >= h {
        return -9.0;
    }
    let mut gains = Vec::new();
    for k in 1..g.cols {
        let x = (g.x + k as f32 * g.cell).round() as i32;
        let (mut line, mut side) = (0.0, 0.0);
        for y in (y0..y0 + gh).step_by(2) {
            line += luma(bgra, w, x, y);
            side += 0.5 * (luma(bgra, w, x - 4, y) + luma(bgra, w, x + 4, y));
        }
        gains.push((line - side) / (gh / 2) as f32);
    }
    for k in 1..g.rows {
        let y = (g.y + k as f32 * g.cell).round() as i32;
        let (mut line, mut side) = (0.0, 0.0);
        for x in (x0..x0 + gw).step_by(2) {
            line += luma(bgra, w, x, y);
            side += 0.5 * (luma(bgra, w, x, y - 4) + luma(bgra, w, x, y + 4));
        }
        gains.push((line - side) / (gw / 2) as f32);
    }
    gains.sort_by(|a, b| a.partial_cmp(b).unwrap());
    gains[(gains.len() as f32 * 0.7) as usize]
}

/// Is descriptor pixel `i` under a printed stack size of `digits` digits? (The number is drawn over the
/// art, so comparing those pixels with clean icon art only adds noise: 0.62 instead of 0.8+.)
fn under_digits(i: usize, digits: usize) -> bool {
    let (x, y) = (i % IN, i / IN);
    // descriptor pixel -> cell pixel at 1440p: 2.5 px per step, starting at 7.5
    digits > 0 && (y as f32 * 2.5 + 7.5) < 25.0 && (x as f32 * 2.5 + 7.5) < 13.0 + 10.0 * digits as f32
}

/// Per-channel mean removed, unit length; pixels under the stack size are left out.
fn normalise(raw: &[f32], digits: usize) -> Vec<f32> {
    let mut v = raw.to_vec();
    let used: Vec<usize> = (0..IN * IN).filter(|&i| !under_digits(i, digits)).collect();
    for c in 0..3 {
        let mean = used.iter().map(|&i| raw[i * 3 + c]).sum::<f32>() / used.len() as f32;
        (0..IN * IN).for_each(|i| v[i * 3 + c] = if under_digits(i, digits) { 0.0 } else { raw[i * 3 + c] - mean });
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-3 { v.iter_mut().for_each(|x| *x /= norm) } else { v.fill(0.0) }
    v
}

fn descriptor_from(img: &RgbImage) -> Vec<f32> {
    let small = resize(img, CROP as u32, CROP as u32, FilterType::Triangle);
    let mut v = Vec::with_capacity(DIM);
    for y in 3..3 + IN as u32 {
        for x in 3..3 + IN as u32 {
            let p = small.get_pixel(x, y);
            v.extend([p[0] as f32, p[1] as f32, p[2] as f32]);
        }
    }
    v
}

/// Descriptor of one grid cell, or None if the cell is empty / off-screen.
pub fn describe_cell(bgra: &[u8], w: i32, h: i32, x: f32, y: f32, cell: f32) -> Option<Vec<f32>> {
    let (cx, cy, cs) = (x.round() as i32, y.round() as i32, cell.round() as i32);
    if cx < 0 || cy < 0 || cx + cs > w || cy + cs > h || cs < 16 {
        return None;
    }
    let mut img = RgbImage::new(cs as u32, cs as u32);
    let (mut sum, mut sq, mut max, mut n) = (0.0f64, 0.0f64, 0.0f32, 0.0f64);
    let m0 = (cs as f32 * 8.0 / 70.0) as i32;
    for yy in 0..cs {
        for xx in 0..cs {
            let p = (((cy + yy) * w + cx + xx) * 4) as usize;
            img.put_pixel(xx as u32, yy as u32, image::Rgb([bgra[p + 2], bgra[p + 1], bgra[p]]));
            if xx >= m0 && xx < cs - m0 && yy >= m0 && yy < cs - m0 {
                let l = luma(bgra, w, cx + xx, cy + yy);
                sum += l as f64;
                sq += (l * l) as f64;
                max = max.max(l);
                n += 1.0;
            }
        }
    }
    let var = sq / n - (sum / n).powi(2);
    if var.max(0.0).sqrt() < 9.0 && max < 60.0 {
        return None; // empty cell
    }
    Some(descriptor_from(&img))
}

/// Descriptor of an icon (RGBA art) as it would look on an empty cell.
pub fn describe_icon(icon: &RgbaImage) -> Vec<f32> {
    let mut img = RgbImage::new(icon.width(), icon.height());
    for (x, y, p) in icon.enumerate_pixels() {
        let a = p[3] as f32 / 255.0;
        let mix = |c: u8, b: u8| (c as f32 * a + b as f32 * (1.0 - a)) as u8;
        img.put_pixel(x, y, image::Rgb([mix(p[0], GRID_BG[0]), mix(p[1], GRID_BG[1]), mix(p[2], GRID_BG[2])]));
    }
    descriptor_from(&img)
}

/// Share of the cell's variance explained by the art through one monotone-ish curve common to red, green and
/// blue: art values are put in 24 equal groups, and what varies inside a group is what the art cannot explain.
fn explained(cell: &[f32], art: &[f32], digits: usize) -> f32 {
    let mut v: Vec<(f32, f32)> = (0..DIM).filter(|i| !under_digits(i / 3, digits)).map(|i| (art[i], cell[i])).collect();
    v.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let spread = |g: &[(f32, f32)]| {
        let m = g.iter().map(|p| p.1).sum::<f32>() / g.len() as f32;
        g.iter().map(|p| (p.1 - m).powi(2)).sum::<f32>()
    };
    let total = spread(&v);
    if total < 1e-3 { 0.0 } else { 1.0 - v.chunks(v.len().div_ceil(24)).map(spread).sum::<f32>() / total }
}
/// Icons whose [`explained`] shares differ by less than this cannot be told apart.
const SAME_ART: f32 = 0.012;

pub struct IconLib {
    names: Vec<String>,
    /// Normalised descriptors, one set per printed-digit count (0 = no number .. 3 = three or more).
    vecs: [Vec<f32>; 4],
    raw: Vec<Vec<f32>>,
}

impl IconLib {
    pub fn new() -> Self {
        Self { names: vec![], vecs: Default::default(), raw: vec![] }
    }
    pub fn add(&mut self, name: &str, icon: &RgbaImage) {
        self.names.push(name.to_string());
        let raw = describe_icon(icon);
        for (d, set) in self.vecs.iter_mut().enumerate() {
            set.extend(normalise(&raw, d));
        }
        self.raw.push(raw);
    }
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// The `n` best (name, score) for a cell showing a number of `digits` digits, best first.
    pub fn top(&self, desc: &[f32], digits: usize, n: usize) -> Vec<(&str, f32)> {
        self.top_index(desc, digits, n).into_iter().map(|(i, s)| (self.names[i].as_str(), s)).collect()
    }

    fn top_index(&self, desc: &[f32], digits: usize, n: usize) -> Vec<(usize, f32)> {
        let d = digits.min(3);
        let q = normalise(desc, d);
        let mut scored: Vec<(usize, f32)> = self.vecs[d].chunks_exact(DIM).enumerate()
            .map(|(i, v)| (i, v.iter().zip(&q).map(|(a, b)| a * b).sum::<f32>())).collect();
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
        scored.truncate(n);
        scored
    }

    /// The best match and everything within `tie` of it.
    pub fn candidates(&self, desc: &[f32], digits: usize, tie: f32) -> Vec<(&str, f32)> {
        let v = self.top_index(desc, digits, 12);
        let best = v.first().map_or(0.0, |s| s.1);
        // Tints hardly show in that score, and the game's picture has more contrast than the art. So the
        // look-alikes are compared again by how well *one* brightness curve explains all three channels.
        let mut near: Vec<(f32, usize, f32)> = v.into_iter().take_while(|s| s.1 >= best - tie.max(0.05)).map(|(i, s)| (explained(desc, &self.raw[i], digits), i, s)).collect();
        near.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
        let first = near.first().map_or(0.0, |n| n.0);
        near.into_iter().take_while(|n| n.0 >= first - SAME_ART).map(|(_, i, s)| (self.names[i].as_str(), s)).collect()
    }

    /// How much the cell looks like one given item (0 if there is no art for it).
    pub fn score_of(&self, desc: &[f32], digits: usize, name: &str) -> f32 {
        let q = normalise(desc, digits.min(3));
        self.names.iter().zip(self.vecs[digits.min(3)].chunks_exact(DIM)).filter(|(n, _)| *n == name)
            .map(|(_, v)| v.iter().zip(&q).map(|(a, b)| a * b).sum::<f32>()).fold(0.0, f32::max)
    }
}

impl Default for IconLib {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug)]
pub struct CellMark {
    pub x: f32,
    pub y: f32,
    pub size: f32,
    pub panel: usize,   // 0 stash, 1 inventory
    pub col: usize,
    pub row: usize,
    pub name: String,   // best match
    pub count: Count,   // stack size read from the cell corner
    pub qty: u32,       // what the value is multiplied by (1 unless a count was read)
    pub unit_ex: f64,   // one unit, conservative
    pub value_ex: f64,  // whole stack, conservative: the lowest price among the near-ties
    pub max_ex: f64,    // whole stack, the highest
    pub ties: usize,
    pub score: f32,
}

/// What one open panel is worth, from the items we could price.
#[derive(Clone, Debug, Default)]
pub struct PanelSummary {
    pub total_ex: f64,       // conservative total
    pub max_ex: f64,         // optimistic total (the highest price among look-alike readings)
    pub priced: usize,       // cells that were recognised and priced
    pub unpriced: usize,     // non-empty cells we could not price (unknown art, gear, parts of big items)
    pub unreadable: usize,   // priced cells whose stack size could not be read (counted as 1)
    pub unidentified: usize, // stacks (cells with a count) that no icon matched: their value is missing
    pub top: Vec<(String, u32, f64)>, // most valuable stacks: name, count, value
}

impl PanelSummary {
    /// True when the figures are a floor, not an estimate: some stack sizes were not readable.
    pub fn lower_bound(&self) -> bool {
        self.unreadable > 0
    }
}

pub struct GridScan {
    pub marks: Vec<CellMark>,
    pub summary: PanelSummary,
}

pub struct FrameScan {
    pub marks: Vec<CellMark>,
    pub panels: [Option<PanelSummary>; 2], // stash, inventory: Some when that panel is open
}

/// Recognise and price the items in one open panel, reading stack sizes from the cell corners.
pub fn scan_grid(bgra: &[u8], w: i32, h: i32, g: &Grid, panel: usize, lib: &IconLib, price_ex: &dyn Fn(&str) -> Option<f64>) -> GridScan {
    let mut marks = Vec::new();
    let mut summary = PanelSummary::default();
    for r in 0..g.rows {
        for c in 0..g.cols {
            let (x, y) = (g.x + c as f32 * g.cell, g.y + r as f32 * g.cell);
            let Some(desc) = describe_cell(bgra, w, h, x, y, g.cell) else { continue };
            let count = digits::read_count(bgra, w, h, x, y, g.cell);
            // at an unsupported resolution every cell is `Unreadable`, which says nothing about stacking
            let is_stack = count != Count::Single && digits::supported(g.cell);
            let prices_of = |cands: &[(&str, f32)]| -> Vec<f64> { cands.iter().filter_map(|(n, _)| price_ex(n)).collect() };
            let digits = count.digits();
            let cands = lib.candidates(&desc, digits, TIE);
            let found = cands.first().copied().filter(|&(_, sc)| sc >= MIN_SCORE).and_then(|(best, sc)| {
                let p = prices_of(&cands);
                (!p.is_empty()).then(|| (best.to_string(), sc, p, cands.len()))
            });
            let Some((name, score, prices, ties)) = found else {
                summary.unpriced += 1;
                summary.unidentified += is_stack as usize;
                continue;
            };
            let qty = count.qty();
            let lo = prices.iter().copied().fold(f64::MAX, f64::min);
            let hi = prices.iter().copied().fold(f64::MIN, f64::max);
            summary.unreadable += (count == Count::Unreadable) as usize;
            summary.priced += 1;
            summary.total_ex += lo * qty as f64;
            summary.max_ex += hi * qty as f64;
            marks.push(CellMark {
                x, y, size: g.cell, panel, col: c, row: r, name, count, qty, unit_ex: lo,
                value_ex: lo * qty as f64, max_ex: hi * qty as f64, ties, score,
            });
        }
    }
    let mut top: Vec<&CellMark> = marks.iter().collect();
    top.sort_by(|a, b| b.value_ex.partial_cmp(&a.value_ex).unwrap());
    summary.top = top.into_iter().take(5).map(|m| (m.name.clone(), m.qty, m.value_ex)).collect();
    GridScan { marks, summary }
}

/// Would the item under the cursor pop up a tooltip that covers other cells? (Also true for an item held
/// in the hand.) Over an empty cell, or away from the grid, the whole panel is readable.
pub fn cursor_on_item(bgra: &[u8], w: i32, h: i32, cx: f32, cy: f32) -> bool {
    layout(w, h).into_iter().chain(currency_slots(h).into_iter().map(|s| s.0)).any(|g| {
        let (c, r) = (((cx - g.x) / g.cell).floor(), ((cy - g.y) / g.cell).floor());
        c >= 0.0 && r >= 0.0 && c < g.cols as f32 && r < g.rows as f32
            && describe_cell(bgra, w, h, g.x + c * g.cell, g.y + r * g.cell, g.cell).is_some()
    })
}

/// Item slots of the currency stash tab, which has its own layout: top-left corners at 1440p of the 70 px
/// square centred in each frame, and the item the slot is reserved for ("" = holds anything, or not seen yet).
const CURRENCY: &[(f32, &[(f32, &str)])] = &[
    (204.5, &[(50.0, "Orb of Transmutation"), (131.0, "Greater Orb of Transmutation"), (211.5, "Perfect Orb of Transmutation"),
              (320.0, "Orb of Alchemy"), (410.0, "Vaal Orb"), (500.0, "Orb of Annulment"),
              (607.5, "Lesser Jeweller's Orb"), (688.5, "Greater Jeweller's Orb"), (770.5, "Perfect Jeweller's Orb")]),
    (294.5, &[(50.0, "Orb of Augmentation"), (131.0, "Greater Orb of Augmentation"), (211.5, "Perfect Orb of Augmentation"),
              (320.0, "Orb of Chance"), (410.0, "Fracturing Orb"), (500.0, ""), (770.5, "Artificer's Orb")]),
    (384.5, &[(50.0, "Regal Orb"), (131.0, "Greater Regal Orb"), (211.5, "Perfect Regal Orb"), (364.5, ""), (454.0, "")]),
    (412.0, &[(589.5, "Arcanist's Etcher"), (679.5, "Armourer's Scrap"), (770.5, "Blacksmith's Whetstone")]),
    (474.5, &[(50.0, "Exalted Orb"), (131.0, "Greater Exalted Orb"), (211.5, "Perfect Exalted Orb")]),
    (502.0, &[(679.5, "Glassblower's Bauble"), (770.5, "Gemcutter's Prism")]),
    (564.5, &[(50.0, "Chaos Orb"), (131.0, "Greater Chaos Orb"), (211.5, "Perfect Chaos Orb")]),
    (619.5, &[(770.5, "Scroll of Wisdom")]),
    (736.0, &[(275.0, "Transmutation Shard"), (365.0, "Regal Shard"), (455.0, "Chance Shard"), (545.0, "")]),
    (835.5, &[(167.0, ""), (248.0, ""), (329.0, ""), (410.0, ""), (491.0, ""), (572.0, ""), (653.0, "")]),
    (916.5, &[(167.0, ""), (248.0, ""), (329.0, ""), (410.0, ""), (491.0, ""), (572.0, ""), (653.0, "")]),
];

pub fn currency_slots(h: i32) -> Vec<(Grid, &'static str)> {
    let s = h as f32 / REF_H;
    CURRENCY.iter().flat_map(|(y, xs)| xs.iter().map(move |(x, name)| (Grid { x: x * s, y: y * s, cell: 70.0 * s, cols: 1, rows: 1 }, *name))).collect()
}

/// The currency tab, if that is what the open stash shows. The icons only have to confirm the layout (most
/// reserved slots look like their item); what a slot holds, tier included, then follows from its place.
pub fn scan_currency(bgra: &[u8], w: i32, h: i32, lib: &IconLib, price_ex: &dyn Fn(&str) -> Option<f64>) -> Option<GridScan> {
    let mut all = GridScan { marks: vec![], summary: PanelSummary::default() };
    let (mut filled, mut confirmed) = (0, 0);
    for (i, (g, name)) in currency_slots(h).iter().enumerate() {
        let s = &mut all.summary;
        if name.is_empty() {
            let one = scan_grid(bgra, w, h, g, 0, lib, price_ex);
            s.priced += one.summary.priced;
            s.unpriced += one.summary.unpriced;
            s.unidentified += one.summary.unidentified;
            s.unreadable += one.summary.unreadable;
            s.total_ex += one.summary.total_ex;
            s.max_ex += one.summary.max_ex;
            all.marks.extend(one.marks.into_iter().map(|m| CellMark { col: i, ..m }));
            continue;
        }
        let Some(desc) = describe_cell(bgra, w, h, g.x, g.y, g.cell) else { continue };
        // these slots always print a number, so none found means it was not read
        let count = match digits::read_count(bgra, w, h, g.x, g.y, g.cell) {
            Count::Single => Count::Unreadable,
            c => c,
        };
        let looks = lib.candidates(&desc, count.digits(), TIE);
        let score = looks.first().map_or(0.0, |l| l.1);
        filled += 1;
        confirmed += (score >= 0.5 && looks.iter().any(|l| l.0 == *name)) as usize;
        if lib.score_of(&desc, count.digits(), name) < 0.55 {
            s.unpriced += 1; // something covers it, usually a tooltip (0.45 at most; the real thing 0.72 and up)
            continue;
        }
        let Some(unit) = price_ex(name) else {
            s.unpriced += 1;
            continue;
        };
        let (qty, value) = (count.qty(), unit * count.qty() as f64);
        s.unreadable += (count == Count::Unreadable) as usize;
        s.priced += 1;
        s.total_ex += value;
        s.max_ex += value;
        all.marks.push(CellMark { x: g.x, y: g.y, size: g.cell, panel: 0, col: i, row: 0, name: name.to_string(), count, qty, unit_ex: unit,
                                  value_ex: value, max_ex: value, ties: 1, score });
    }
    if confirmed < 5 || confirmed * 10 < filled * 7 {
        return None;
    }
    let mut top: Vec<&CellMark> = all.marks.iter().collect();
    top.sort_by(|a, b| b.value_ex.partial_cmp(&a.value_ex).unwrap());
    all.summary.top = top.into_iter().take(5).map(|m| (m.name.clone(), m.qty, m.value_ex)).collect();
    Some(all)
}

/// Which panels are open: [stash, inventory].
pub fn panels_open(bgra: &[u8], w: i32, h: i32) -> [bool; 2] {
    let [a, b] = layout(w, h);
    [grid_score(bgra, w, h, &a) >= GRID_OPEN, grid_score(bgra, w, h, &b) >= GRID_OPEN]
}

/// Scan both panels (only the ones whose grid is visible).
pub fn scan_frame(bgra: &[u8], w: i32, h: i32, lib: &IconLib, stash_titled: bool, price_ex: &dyn Fn(&str) -> Option<f64>) -> FrameScan {
    let mut out = FrameScan { marks: vec![], panels: [None, None] };
    for (i, g) in layout(w, h).iter().enumerate() {
        if grid_score(bgra, w, h, g) >= GRID_OPEN {
            let scan = scan_grid(bgra, w, h, g, i, lib, price_ex);
            out.marks.extend(scan.marks);
            out.panels[i] = Some(scan.summary);
        } else if let Some(scan) = (i == 0 && stash_titled).then(|| scan_currency(bgra, w, h, lib, price_ex)).flatten() {
            out.marks.extend(scan.marks);
            out.panels[i] = Some(scan.summary);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic textured "icon": a coloured blob with some structure.
    fn icon(seed: u32) -> RgbaImage {
        let mut im = RgbaImage::new(108, 108);
        let (cr, cg, cb) = ((seed * 67 % 200 + 40) as f32, (seed * 131 % 200 + 40) as f32, (seed * 29 % 200 + 40) as f32);
        for (x, y, p) in im.enumerate_pixels_mut() {
            let (dx, dy) = (x as f32 - 54.0, y as f32 - 54.0);
            let r = (dx * dx + dy * dy).sqrt();
            if r < 44.0 {
                let wave = ((x as f32 * (0.15 + seed as f32 * 0.03)).sin() * (y as f32 * (0.2 + seed as f32 * 0.02)).cos() + 1.0) * 0.5;
                *p = image::Rgba([(cr * (0.4 + wave)).min(255.0) as u8, (cg * (0.6 + 0.4 * wave)).min(255.0) as u8, (cb * (1.0 - 0.5 * wave)).min(255.0) as u8, 255]);
            }
        }
        im
    }

    /// Art that looks nothing like the disk-shaped icons above: diagonal stripes edge to edge.
    fn stripes() -> RgbaImage {
        let mut im = RgbaImage::new(108, 108);
        for (x, y, p) in im.enumerate_pixels_mut() {
            let on = ((x + y) / 9) % 2 == 0;
            *p = if on { image::Rgba([210, 40, 30, 255]) } else { image::Rgba([20, 160, 90, 255]) };
        }
        im
    }

    /// A frame with a panel-like grid and, optionally, icons in some cells.
    fn frame(w: i32, h: i32, grid: &Grid, placed: &[(usize, usize, u32)]) -> Vec<u8> {
        let art = |seed: u32| if seed == 999 { stripes() } else { icon(seed) };
        let mut f = vec![0u8; (w * h * 4) as usize];
        for p in f.chunks_exact_mut(4) {
            p.copy_from_slice(&[9, 7, 7, 255]); // BGRA ~ (7,7,9)
        }
        let put = |f: &mut Vec<u8>, x: i32, y: i32, l: u8| {
            if x >= 0 && y >= 0 && x < w && y < h {
                let p = ((y * w + x) * 4) as usize;
                f[p] = l;
                f[p + 1] = l;
                f[p + 2] = l;
            }
        };
        for k in 0..=grid.cols {
            let x = (grid.x + k as f32 * grid.cell).round() as i32;
            for y in grid.y as i32..(grid.y + grid.rows as f32 * grid.cell) as i32 {
                put(&mut f, x, y, 34);
            }
        }
        for k in 0..=grid.rows {
            let y = (grid.y + k as f32 * grid.cell).round() as i32;
            for x in grid.x as i32..(grid.x + grid.cols as f32 * grid.cell) as i32 {
                put(&mut f, x, y, 34);
            }
        }
        for &(r, c, seed) in placed {
            let ic = resize(&art(seed), grid.cell as u32, grid.cell as u32, FilterType::Triangle); // icons fill the cell
            let (ox, oy) = (grid.x as i32 + (c as f32 * grid.cell) as i32, grid.y as i32 + (r as f32 * grid.cell) as i32);
            for (x, y, p) in ic.enumerate_pixels() {
                let a = p[3] as f32 / 255.0;
                let px = (((oy + y as i32) * w + ox + x as i32) * 4) as usize;
                for (k, ch) in [p[2], p[1], p[0]].iter().enumerate() {
                    f[px + k] = (*ch as f32 * a + f[px + k] as f32 * (1.0 - a)) as u8;
                }
            }
        }
        f
    }

    #[test]
    fn layout_matches_measured_1440p_geometry() {
        let [stash, inv] = layout(2560, 1440);
        assert_eq!((stash.x, stash.y, stash.cell), (22.0, 168.0, 70.0));
        assert_eq!((inv.x, inv.y, inv.cell, inv.rows), (1695.0, 787.0, 70.0, 5));
        let [s2, i2] = layout(1920, 1080); // UI scales with height, inventory hugs the right edge
        assert_eq!((s2.cell, s2.x), (52.5, 16.5));
        assert!((i2.x - (1920.0 - 865.0 * 0.75)).abs() < 1e-3);
    }

    #[test]
    fn panel_detection_open_vs_closed() {
        let (w, h) = (2560, 1440);
        let [stash, inv] = layout(w, h);
        let open = frame(w, h, &stash, &[]);
        assert!(grid_score(&open, w, h, &stash) > GRID_OPEN);
        assert!(grid_score(&open, w, h, &inv) < 1.0); // inventory grid not drawn
        let closed = frame(w, h, &Grid { x: 5000.0, y: 0.0, cell: 1.0, cols: 1, rows: 1 }, &[]);
        assert!(grid_score(&closed, w, h, &stash) < 1.0);
    }

    #[test]
    fn recognises_icons_and_prices_them_conservatively() {
        let (w, h) = (2560, 1440);
        let [stash, _] = layout(w, h);
        let mut lib = IconLib::new();
        for s in 1..=8 {
            lib.add(&format!("Item {s}"), &icon(s));
        }
        lib.add("Twin A", &icon(20));
        lib.add("Twin B", &icon(20)); // identical art, different prices: the look-alike-family case
        let f = frame(w, h, &stash, &[(0, 0, 3), (4, 5, 7), (11, 11, 20)]);
        let price = |n: &str| match n {
            "Item 3" => Some(100.0), "Item 7" => Some(2.0), "Twin A" => Some(300.0), "Twin B" => Some(1.0), _ => Some(0.5),
        };
        let marks = scan_frame(&f, w, h, &lib, false, &price).marks;
        assert_eq!(marks.len(), 3, "{marks:?}");
        let by = |r: usize, c: usize| marks.iter().find(|m| m.x == stash.x + c as f32 * 70.0 && m.y == stash.y + r as f32 * 70.0).unwrap();
        assert_eq!((by(0, 0).name.as_str(), by(0, 0).value_ex), ("Item 3", 100.0));
        assert_eq!(by(4, 5).value_ex, 2.0);
        let twin = by(11, 11);
        assert_eq!((twin.ties, twin.value_ex, twin.max_ex), (2, 1.0, 300.0)); // conservative = cheapest reading
    }

    #[test]
    fn stack_counts_multiply_the_unit_price_and_flag_unreadable_ones() {
        let (w, h) = (2560, 1440);
        let [stash, _] = layout(w, h);
        let mut lib = IconLib::new();
        for s in 1..=8 {
            lib.add(&format!("Item {s}"), &icon(s));
        }
        let mut f = frame(w, h, &stash, &[(0, 0, 3), (1, 0, 4), (2, 0, 5)]);
        let at = |r: usize, c: usize| ((stash.x + c as f32 * 70.0) as i32, (stash.y + r as f32 * 70.0) as i32);
        crate::digits::paint_count(&mut f, w, at(0, 0).0, at(0, 0).1, 15); // 15 x Item 3
        crate::digits::paint_count(&mut f, w, at(1, 0).0, at(1, 0).1, 321); // 321 x Item 4
        // a number whose shape is not in the glyph table (like an 8 today): unreadable, counted once
        let block = ["########"; 15];
        crate::digits::paint_rows(&mut f, w, at(2, 0).0 + 10, at(2, 0).1 + 8, &block);
        let price = |n: &str| match n { "Item 3" => Some(100.0), "Item 4" => Some(2.0), _ => Some(5.0) };
        let scan = scan_frame(&f, w, h, &lib, false, &price);
        let by = |r: usize, c: usize| scan.marks.iter().find(|m| (m.row, m.col) == (r, c)).unwrap();
        assert_eq!((by(0, 0).count, by(0, 0).qty, by(0, 0).value_ex), (Count::Value(15), 15, 1500.0));
        assert_eq!((by(1, 0).qty, by(1, 0).value_ex), (321, 642.0));
        assert_eq!((by(2, 0).count, by(2, 0).qty, by(2, 0).value_ex), (Count::Unreadable, 1, 5.0));
        let sum = scan.panels[0].as_ref().unwrap();
        assert_eq!((sum.priced, sum.unreadable, sum.total_ex), (3, 1, 1500.0 + 642.0 + 5.0));
        assert!(sum.lower_bound());
        assert_eq!(sum.top[0], ("Item 3".to_string(), 15, 1500.0));
    }

    #[test]
    fn the_printed_number_does_not_lower_the_match() {
        let (w, h) = (2560, 1440);
        let [stash, _] = layout(w, h);
        let mut lib = IconLib::new();
        (1..=8).for_each(|s| lib.add(&format!("Item {s}"), &icon(s)));
        let clean = frame(w, h, &stash, &[(0, 0, 3)]);
        let mut f = clean.clone();
        crate::digits::paint_count(&mut f, w, stash.x as i32, stash.y as i32, 321);
        let desc = |f: &[u8]| describe_cell(f, w, h, stash.x, stash.y, stash.cell).unwrap();
        let (base, masked, unmasked) = (lib.top(&desc(&clean), 0, 1)[0].1, lib.top(&desc(&f), 3, 1)[0].1, lib.top(&desc(&f), 0, 1)[0].1);
        assert!(masked > base - 0.02 && masked > unmasked + 0.02, "clean {base:.3} masked {masked:.3} unmasked {unmasked:.3}");
    }

    #[test]
    fn unknown_icons_and_empty_cells_are_ignored() {
        let (w, h) = (2560, 1440);
        let [stash, _] = layout(w, h);
        let mut lib = IconLib::new();
        for s in 1..=5 {
            lib.add(&format!("Item {s}"), &icon(s));
        }
        let f = frame(w, h, &stash, &[(2, 2, 999)]); // art not in the library
        let scan = scan_frame(&f, w, h, &lib, false, &|_| Some(999.0));
        assert!(scan.marks.is_empty(), "{:?}", scan.marks);
        assert_eq!(scan.panels[0].as_ref().unwrap().unpriced, 1); // seen, but not priced
    }
}
