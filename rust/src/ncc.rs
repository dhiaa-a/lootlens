//! Grayscale images and normalised cross-correlation (template matching).
//!
//! Search is cheap in steady state: a tight window around the predicted
//! position at half resolution. When a label is lost or new, a wide window is
//! searched coarse-to-fine (quarter resolution first, then refined).

#[derive(Clone, Debug, Default)]
pub struct Gray {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

impl Gray {
    pub fn new(w: usize, h: usize) -> Self {
        Self { w, h, data: vec![0; w * h] }
    }

    /// Half-resolution luma from a BGRA buffer (2x2 box average).
    pub fn half_from_bgra(bgra: &[u8], w: usize, h: usize) -> Gray {
        let (hw, hh) = (w / 2, h / 2);
        let mut out = Gray::new(hw, hh);
        for y in 0..hh {
            let r0 = (2 * y) * w * 4;
            let r1 = (2 * y + 1) * w * 4;
            for x in 0..hw {
                let mut s = 0u32;
                for (r, dx) in [(r0, 0), (r0, 1), (r1, 0), (r1, 1)] {
                    let p = r + (2 * x + dx) * 4;
                    s += (29 * bgra[p] as u32 + 150 * bgra[p + 1] as u32 + 77 * bgra[p + 2] as u32) >> 8;
                }
                out.data[y * hw + x] = (s / 4) as u8;
            }
        }
        out
    }

    pub fn downsample2(&self) -> Gray {
        let (qw, qh) = (self.w / 2, self.h / 2);
        let mut out = Gray::new(qw, qh);
        for y in 0..qh {
            for x in 0..qw {
                let i = (2 * y) * self.w + 2 * x;
                let s = self.data[i] as u32 + self.data[i + 1] as u32 + self.data[i + self.w] as u32 + self.data[i + self.w + 1] as u32;
                out.data[y * qw + x] = (s / 4) as u8;
            }
        }
        out
    }

    pub fn crop(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> Gray {
        let (x1, y1) = (x1.min(self.w), y1.min(self.h));
        let (w, h) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
        let mut out = Gray::new(w, h);
        for y in 0..h {
            out.data[y * w..(y + 1) * w].copy_from_slice(&self.data[(y0 + y) * self.w + x0..(y0 + y) * self.w + x0 + w]);
        }
        out
    }

    pub fn std_dev(&self) -> f64 {
        if self.data.is_empty() {
            return 0.0;
        }
        let n = self.data.len() as f64;
        let mean = self.data.iter().map(|&v| v as f64).sum::<f64>() / n;
        (self.data.iter().map(|&v| (v as f64 - mean).powi(2)).sum::<f64>() / n).sqrt()
    }
}

#[derive(Clone, Debug)]
struct Stats {
    sum: u64,
    sq: u64,
    n: f64,
}

fn stats(g: &Gray) -> Stats {
    let (mut sum, mut sq) = (0u64, 0u64);
    for &v in &g.data {
        sum += v as u64;
        sq += (v as u64) * (v as u64);
    }
    Stats { sum, sq, n: g.data.len() as f64 }
}

/// A template with precomputed statistics at half and quarter resolution.
#[derive(Clone, Debug)]
pub struct Template {
    pub half: Gray,
    pub quarter: Gray,
    sh: Stats,
    sq: Stats,
}

impl Template {
    pub fn new(half: Gray) -> Self {
        let quarter = half.downsample2();
        let (sh, sq) = (stats(&half), stats(&quarter));
        Self { half, quarter, sh, sq }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Match {
    pub x: f64, // top-left in region coordinates (sub-pixel)
    pub y: f64,
    pub score: f32,
}

fn ncc_at(region: &Gray, tpl: &Gray, st: &Stats, x: usize, y: usize) -> f32 {
    let (tw, th) = (tpl.w, tpl.h);
    let (mut dot, mut sum, mut sq) = (0u32, 0u32, 0u32);
    for j in 0..th {
        let r = &region.data[(y + j) * region.w + x..(y + j) * region.w + x + tw];
        let t = &tpl.data[j * tw..(j + 1) * tw];
        for k in 0..tw {
            let (a, b) = (r[k] as u32, t[k] as u32);
            dot += a * b;
            sum += a;
            sq += a * a;
        }
    }
    let n = st.n;
    let num = dot as f64 - (sum as f64 * st.sum as f64) / n;
    let den = ((sq as f64 - (sum as f64).powi(2) / n) * (st.sq as f64 - (st.sum as f64).powi(2) / n)).sqrt();
    if den < 1e-6 { 0.0 } else { (num / den) as f32 }
}

/// Best integer position with the template's top-left in [x0,x1] x [y0,y1] (inclusive).
fn scan(region: &Gray, tpl: &Gray, st: &Stats, x0: i64, y0: i64, x1: i64, y1: i64) -> Option<(f32, usize, usize)> {
    if region.w < tpl.w || region.h < tpl.h {
        return None;
    }
    let (mx, my) = ((region.w - tpl.w) as i64, (region.h - tpl.h) as i64);
    let (x0, y0, x1, y1) = (x0.max(0), y0.max(0), x1.min(mx), y1.min(my));
    if x0 > x1 || y0 > y1 {
        return None;
    }
    let mut best: Option<(f32, usize, usize)> = None;
    for y in y0..=y1 {
        for x in x0..=x1 {
            let s = ncc_at(region, tpl, st, x as usize, y as usize);
            if best.is_none_or(|b| s > b.0) {
                best = Some((s, x as usize, y as usize));
            }
        }
    }
    best
}

fn subpixel(region: &Gray, tpl: &Gray, st: &Stats, x: usize, y: usize, c: f32) -> (f64, f64) {
    let (mx, my) = (region.w - tpl.w, region.h - tpl.h);
    let par = |l: f32, c: f32, r: f32| -> f64 {
        let den = l - 2.0 * c + r;
        if den < 0.0 { (0.5 * (l - r) / den).clamp(-0.5, 0.5) as f64 } else { 0.0 }
    };
    let dx = if x > 0 && x < mx { par(ncc_at(region, tpl, st, x - 1, y), c, ncc_at(region, tpl, st, x + 1, y)) } else { 0.0 };
    let dy = if y > 0 && y < my { par(ncc_at(region, tpl, st, x, y - 1), c, ncc_at(region, tpl, st, x, y + 1)) } else { 0.0 };
    (x as f64 + dx, y as f64 + dy)
}

/// Tight search at half resolution around `(cx, cy)` (template top-left), +-`r` pixels.
pub fn search_tight(region: &Gray, tpl: &Template, cx: f64, cy: f64, r: i64) -> Option<Match> {
    let (cx, cy) = (cx.round() as i64, cy.round() as i64);
    let (s, x, y) = scan(region, &tpl.half, &tpl.sh, cx - r, cy - r, cx + r, cy + r)?;
    let (fx, fy) = subpixel(region, &tpl.half, &tpl.sh, x, y, s);
    Some(Match { x: fx, y: fy, score: s })
}

/// Wide coarse-to-fine search: quarter resolution over the window, refined at half resolution.
pub fn search_wide(region: &Gray, tpl: &Template, x0: i64, y0: i64, x1: i64, y1: i64) -> Option<Match> {
    let quarter = region.downsample2();
    let (cs, cx, cy) = scan(&quarter, &tpl.quarter, &tpl.sq, x0 / 2, y0 / 2, x1 / 2 + 1, y1 / 2 + 1)?;
    if cs < 0.35 {
        return None;
    }
    let (s, x, y) = scan(region, &tpl.half, &tpl.sh, 2 * cx as i64 - 3, 2 * cy as i64 - 3, 2 * cx as i64 + 3, 2 * cy as i64 + 3)?;
    let (fx, fy) = subpixel(region, &tpl.half, &tpl.sh, x, y, s);
    Some(Match { x: fx, y: fy, score: s })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A smooth, textured, continuous scene sampled at (fractional) offsets.
    fn scene(w: usize, h: usize, ox: f64, oy: f64) -> Gray {
        let mut g = Gray::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f64 + ox, y as f64 + oy);
                let v = 128.0 + 40.0 * (fx * 0.31).sin() * (fy * 0.23).cos() + 35.0 * (fx * 0.11 + fy * 0.17).sin()
                    + 25.0 * ((fx * 0.07).cos() * (fy * 0.13).sin());
                g.data[y * w + x] = v.clamp(0.0, 255.0) as u8;
            }
        }
        g
    }

    #[test]
    fn finds_exact_integer_shift() {
        let world = scene(400, 240, 0.0, 0.0);
        let tpl = Template::new(world.crop(150, 90, 210, 120));
        let region = scene(400, 240, 0.0, 0.0);
        let m = search_tight(&region, &tpl, 148.0, 92.0, 6).unwrap();
        assert!((m.x - 150.0).abs() < 0.2 && (m.y - 90.0).abs() < 0.2 && m.score > 0.99, "{m:?}");
    }

    #[test]
    fn subpixel_accuracy() {
        let tpl = Template::new(scene(400, 240, 0.0, 0.0).crop(150, 90, 210, 120));
        for (dx, dy) in [(0.4, 0.0), (-0.3, 0.25), (0.5, -0.45)] {
            // scene sampled dx,dy later == content moved by (-dx,-dy)
            let region = scene(400, 240, dx, dy);
            let m = search_tight(&region, &tpl, 150.0, 90.0, 4).unwrap();
            assert!((m.x - (150.0 - dx)).abs() < 0.2 && (m.y - (90.0 - dy)).abs() < 0.2, "want ({},{}) got {m:?}", 150.0 - dx, 90.0 - dy);
        }
    }

    #[test]
    fn wide_search_finds_far_template() {
        let tpl = Template::new(scene(600, 400, 0.0, 0.0).crop(300, 200, 360, 232));
        let region = scene(600, 400, -50.0, -30.0); // content moved by (+50,+30)
        let m = search_wide(&region, &tpl, 250, 150, 450, 330).unwrap();
        assert!((m.x - 350.0).abs() < 1.0 && (m.y - 230.0).abs() < 1.0 && m.score > 0.9, "{m:?}");
    }

    #[test]
    fn rejects_wrong_content() {
        let tpl = Template::new(scene(400, 240, 0.0, 0.0).crop(150, 90, 210, 120));
        let mut noise = Gray::new(400, 240);
        let mut s = 12345u32;
        for v in noise.data.iter_mut() {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            *v = (s >> 24) as u8;
        }
        assert!(search_tight(&noise, &tpl, 150.0, 90.0, 6).unwrap().score < 0.5);
    }
}
