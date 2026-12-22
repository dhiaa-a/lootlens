//! Colour analysis of an OCR'd text box: is this a unique-coloured label,
//! what rarity colour is a tooltip header, and so on.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    #[default]
    Other,
    Unique,
    STier,
}

pub type Rgb = [f32; 3];

const UNIQUE_BG: Rgb = [188.0, 96.0, 37.0]; // NeverSink unique label background
const UNIQUE_FG: Rgb = [175.0, 96.0, 37.0]; // game default unique text colour

fn dist(a: Rgb, b: Rgb) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn median(v: &mut [u8]) -> f32 {
    let mid = v.len() / 2;
    *v.select_nth_unstable(mid).1 as f32
}

/// (background RGB, text RGB) of the label under an OCR box. Pixels split by
/// luminance (Otsu): the larger group is the background, the smaller the glyphs.
pub fn label_colors(bgra: &[u8], w: i32, h: i32, x: i32, y: i32, bw: i32, bh: i32) -> Option<(Rgb, Rgb)> {
    let (x0, y0, x1, y1) = (x.max(0), y.max(0), (x + bw).min(w), (y + bh).min(h));
    if x1 - x0 < 4 || y1 - y0 < 4 {
        return None;
    }
    let mut lums = Vec::with_capacity(((x1 - x0) * (y1 - y0)) as usize);
    let mut rgb: Vec<[u8; 3]> = Vec::with_capacity(lums.capacity());
    let mut hist = [0f64; 256];
    for yy in y0..y1 {
        let row = (yy * w) as usize * 4;
        for xx in x0..x1 {
            let p = row + xx as usize * 4;
            let (b, g, r) = (bgra[p], bgra[p + 1], bgra[p + 2]);
            let l = ((299 * r as u32 + 587 * g as u32 + 114 * b as u32) / 1000) as u8;
            hist[l as usize] += 1.0;
            lums.push(l);
            rgb.push([r, g, b]);
        }
    }
    let total: f64 = hist.iter().sum();
    let sum_all: f64 = hist.iter().enumerate().map(|(i, c)| i as f64 * c).sum();
    let (mut best_t, mut best_v, mut wb, mut sb) = (0usize, -1.0f64, 0.0f64, 0.0f64);
    for t in 0..256 {
        wb += hist[t];
        if wb == 0.0 || wb == total {
            continue;
        }
        sb += t as f64 * hist[t];
        let (mb, mf) = (sb / wb, (sum_all - sb) / (total - wb));
        let v = wb * (total - wb) * (mb - mf).powi(2);
        if v > best_v {
            best_t = t;
            best_v = v;
        }
    }
    let (mut lo, mut hi): (Vec<[u8; 3]>, Vec<[u8; 3]>) = (Vec::new(), Vec::new());
    for (l, c) in lums.iter().zip(rgb.iter()) {
        if (*l as usize) <= best_t { lo.push(*c) } else { hi.push(*c) }
    }
    if lo.is_empty() || hi.is_empty() {
        return None;
    }
    let (mut bg, mut fg) = if lo.len() >= hi.len() { (lo, hi) } else { (hi, lo) };
    let med = |v: &mut Vec<[u8; 3]>| -> Rgb {
        let mut out = [0f32; 3];
        for c in 0..3 {
            let mut ch: Vec<u8> = v.iter().map(|p| p[c]).collect();
            out[c] = median(&mut ch);
        }
        out
    };
    Some((med(&mut bg), med(&mut fg)))
}

pub fn label_style(bgra: &[u8], w: i32, h: i32, x: i32, y: i32, bw: i32, bh: i32) -> Style {
    let Some((bg, fg)) = label_colors(bgra, w, h, x, y, bw, bh) else { return Style::Other };
    classify_style(bg, fg)
}

pub fn classify_style(bg: Rgb, fg: Rgb) -> Style {
    if dist(bg, UNIQUE_BG) < 50.0 || dist(fg, UNIQUE_FG) < 55.0 {
        return Style::Unique;
    }
    let bg_min = bg[0].min(bg[1]).min(bg[2]);
    if bg_min > 200.0 && fg[0] > 170.0 && fg[1] < 90.0 && fg[2] < 90.0 {
        return Style::STier; // NeverSink top tier: red text on white
    }
    Style::Other
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rarity {
    Normal,
    Magic,
    Rare,
    Unique,
    Other,
}

/// Rarity from a tooltip header's text colour.
pub fn rarity_from_color(fg: Rgb) -> Rarity {
    const REF: [(Rarity, Rgb); 5] = [
        (Rarity::Normal, [200.0, 200.0, 200.0]),
        (Rarity::Magic, [136.0, 136.0, 255.0]),
        (Rarity::Rare, [255.0, 255.0, 119.0]),
        (Rarity::Unique, [175.0, 96.0, 37.0]),
        (Rarity::Other, [170.0, 158.0, 130.0]), // currency / gems
    ];
    REF.iter().min_by(|a, b| dist(fg, a.1).partial_cmp(&dist(fg, b.1)).unwrap()).map(|r| r.0).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(bg: [u8; 3], fg: [u8; 3]) -> (Vec<u8>, i32, i32) {
        let (w, h) = (300, 60);
        let mut img = vec![0u8; (w * h * 4) as usize];
        for p in img.chunks_exact_mut(4) {
            p[0] = bg[2];
            p[1] = bg[1];
            p[2] = bg[0];
            p[3] = 255;
        }
        for x in (30..250).step_by(24) {
            for y in 22..40 {
                for xx in x..x + 8 {
                    let p = ((y * w + xx) * 4) as usize;
                    img[p] = fg[2];
                    img[p + 1] = fg[1];
                    img[p + 2] = fg[0];
                }
            }
        }
        (img, w, h)
    }

    #[test]
    fn label_styles() {
        let cases = [
            ([188, 96, 37], [0, 0, 0], Style::Unique),
            ([0, 0, 0], [175, 96, 37], Style::Unique),
            ([255, 255, 255], [255, 0, 0], Style::STier),
            ([0, 0, 0], [200, 200, 200], Style::Other),
            ([245, 139, 87], [0, 0, 0], Style::Other),
            ([250, 110, 100], [0, 0, 0], Style::Other), // the coral Soul Core label from the real game
        ];
        for (bg, fg, want) in cases {
            let (img, w, h) = label(bg, fg);
            assert_eq!(label_style(&img, w, h, 20, 15, 260, 30), want, "bg {bg:?} fg {fg:?}");
        }
    }

    #[test]
    fn rarity_colours() {
        assert_eq!(rarity_from_color([140.0, 140.0, 250.0]), Rarity::Magic);
        assert_eq!(rarity_from_color([205.0, 205.0, 205.0]), Rarity::Normal);
        assert_eq!(rarity_from_color([250.0, 250.0, 110.0]), Rarity::Rare);
        assert_eq!(rarity_from_color([180.0, 100.0, 40.0]), Rarity::Unique);
    }
}
