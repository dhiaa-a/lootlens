//! Tiny software 2D canvas for the overlay: rectangles, hairlines, text in the game's typeface (see
//! `Fonts`) and icon blits, composited into a premultiplied-alpha BGRA buffer for `UpdateLayeredWindow`.
//!
//! Why not the GPU: layered OpenGL windows don't present reliably, and a
//! CPU-composited layered window is capturable/excludable like any other,
//! which makes the overlay verifiable. The drawing here is small (a few
//! hundred pixels per badge), so the CPU cost is negligible.

use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color(pub u8, pub u8, pub u8, pub u8); // straight (non-premultiplied) RGBA

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Color(r, g, b, 255)
    }
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Color(r, g, b, a)
    }
    pub fn with_alpha(self, a: u8) -> Self {
        Color(self.0, self.1, self.2, a)
    }
}

pub struct Icon {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>, // straight alpha
}

impl Icon {
    pub fn load(path: &std::path::Path) -> Option<Icon> {
        let img = image::open(path).ok()?.to_rgba8();
        Some(Icon { w: img.width() as usize, h: img.height() as usize, rgba: img.into_raw() })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Rect { x, y, w, h }
    }
}

// --------------------------------------------------------------------- fonts
/// One size of a bitmap font: a sheet of glyphs and where each one is.
struct Atlas {
    px: u32,   // line height
    base: i32, // rows from the top of the line to the baseline
    w: usize,
    cov: Vec<u8>,
    glyphs: HashMap<char, (usize, usize, usize, i32, i32)>, // x, y, width, space before, space after
}

struct Glyph {
    w: usize,
    h: usize,
    dx: i32,
    dy: i32, // top of the bitmap, relative to the baseline
    adv: f32,
    cov: Vec<u8>,
}

/// Text in the game's own typeface where this PC has it: Path of Building installs Fontin as ready-drawn
/// sheets. Otherwise Palatino, which comes with Windows, with small capitals made from its capitals.
pub struct Fonts {
    atlases: Vec<Atlas>,
    ttf: Vec<fontdue::Font>,
    cache: HashMap<(char, u32), Option<Rc<Glyph>>>,
}

fn load_font(path: &str) -> Option<fontdue::Font> {
    let bytes = std::fs::read(path).ok()?;
    fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()).ok()
}

/// Every size of the small capitals the game writes labels and tooltips with. A line of the table reads "GLYPH x y width before after; // code".
fn load_atlases(dir: &std::path::Path) -> Option<Vec<Atlas>> {
    let face = "Fontin SmallCaps";
    let table = String::from_utf8_lossy(&std::fs::read(dir.join(format!("{face}.tgf"))).ok()?).into_owned();
    let mut out: Vec<Atlas> = vec![];
    let numbers = |s: &str| s.split(|c: char| !c.is_ascii_digit() && c != '-').filter_map(|n| n.parse::<i32>().ok()).collect::<Vec<_>>();
    for line in table.lines() {
        let n = numbers(line);
        if line.starts_with("HEIGHT") {
            let px = *n.first()? as u32;
            let img = image::open(dir.join(format!("{face}.{px}.tga"))).ok()?.to_rgba8();
            out.push(Atlas { px, base: 0, w: img.width() as usize, cov: img.pixels().map(|p| p.0[3]).collect(), glyphs: HashMap::new() });
        } else if let ("GLYPH", [x, y, w, before, after, code, ..]) = (line.get(..5).unwrap_or(""), n.as_slice()) {
            if (32..127).contains(code) || (160..256).contains(code) {
                out.last_mut()?.glyphs.insert(char::from(*code as u8), (*x as usize, *y as usize, *w as usize, *before, *after));
            }
        }
    }
    for a in &mut out {
        let (x, y, w, ..) = *a.glyphs.get(&'H')?;
        let inked = |r: &usize| (x..x + w).any(|c| a.cov.get((y + r) * a.w + c).is_some_and(|v| *v > 100));
        a.base = (0..a.px as usize).rev().find(inked)? as i32 + 1;
    }
    (!out.is_empty()).then_some(out)
}

impl Fonts {
    pub fn load() -> Self {
        let win = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
        let ttf: Vec<_> = ["pala.ttf", "seguisym.ttf", "segoeui.ttf", "arial.ttf"].iter().filter_map(|n| load_font(&format!(r"{win}\Fonts\{n}"))).collect();
        let roaming = std::path::PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default());
        let atlases = ["Path of Building Community (PoE2)", "Path of Building Community"].iter()
            .find_map(|d| load_atlases(&roaming.join(d).join("SimpleGraphic").join("Fonts"))).unwrap_or_default();
        log::info!("overlay font: {}", if !atlases.is_empty() { "Fontin (from Path of Building)" } else { "Palatino" });
        if ttf.is_empty() {
            log::warn!("no system fonts found: overlay text may be incomplete");
        }
        Fonts { atlases, ttf, cache: HashMap::new() }
    }

    fn atlas(&self, px: f32) -> Option<&Atlas> {
        self.atlases.iter().min_by_key(|a| (a.px as f32 - px).abs() as u32)
    }

    /// (baseline, line height) in pixels for text of size `px`, which is the height of a whole line.
    pub fn line(&self, px: f32) -> (f32, f32) {
        self.atlas(px).map_or((px * 0.79, px), |a| (a.base as f32, a.px as f32))
    }

    pub fn measure(&mut self, text: &str, px: f32) -> f32 {
        text.chars().filter_map(|c| self.glyph(c, px)).map(|g| g.adv).sum()
    }

    fn glyph(&mut self, ch: char, px: f32) -> Option<Rc<Glyph>> {
        let key = (ch, px.to_bits());
        if let Some(g) = self.cache.get(&key) {
            return g.clone();
        }
        let g = self.draw(ch, px).map(Rc::new);
        self.cache.insert(key, g.clone());
        g
    }

    fn draw(&self, ch: char, px: f32) -> Option<Glyph> {
        if let Some((a, &(x, y, w, before, after))) = self.atlas(px).and_then(|a| a.glyphs.get(&ch).map(|g| (a, g))) {
            let h = a.px as usize;
            let cov = (0..h).flat_map(|r| (0..w).map(move |c| (r, c))).map(|(r, c)| a.cov.get((y + r) * a.w + x + c).copied().unwrap_or(0)).collect();
            return Some(Glyph { w, h, dx: before, dy: -a.base, adv: (before + w as i32 + after) as f32, cov });
        }
        // Fontin's capitals are 0.58 of a line high, Palatino's 0.7 of its size
        let (ch, size) = match ch {
            c if c.is_lowercase() => (c.to_uppercase().next()?, px * 0.83 * 0.8),
            c => (c, px * 0.83),
        };
        let f = self.ttf.iter().find(|f| f.lookup_glyph_index(ch) != 0).or_else(|| self.ttf.first())?;
        let (m, cov) = f.rasterize(ch, size);
        Some(Glyph { w: m.width, h: m.height, dx: m.xmin, dy: -(m.height as i32) - m.ymin, adv: m.advance_width, cov })
    }
}

// -------------------------------------------------------------------- canvas
pub struct Canvas<'a> {
    pub w: i32,
    pub h: i32,
    pub px: &'a mut [u32], // premultiplied ARGB (0xAARRGGBB)
    pub alpha: f32,        // applied to everything drawn, for fading in and out
}

#[inline]
fn blend(dst: &mut u32, c: Color, cov: f32) {
    let a = (c.3 as f32 * cov).clamp(0.0, 255.0);
    if a < 0.5 {
        return;
    }
    let ia = 255.0 - a;
    let d = *dst;
    let (da, dr, dg, db) = ((d >> 24) as f32, ((d >> 16) & 255) as f32, ((d >> 8) & 255) as f32, (d & 255) as f32);
    let k = a / 255.0;
    let oa = a + da * ia / 255.0;
    let or = c.0 as f32 * k + dr * ia / 255.0;
    let og = c.1 as f32 * k + dg * ia / 255.0;
    let ob = c.2 as f32 * k + db * ia / 255.0;
    *dst = ((oa.min(255.0) as u32) << 24) | ((or.min(255.0) as u32) << 16) | ((og.min(255.0) as u32) << 8) | ob.min(255.0) as u32;
}

impl Canvas<'_> {
    pub fn clear(&mut self) {
        self.px.fill(0);
    }

    fn bounds(&self, r: Rect, pad: f32) -> (i32, i32, i32, i32) {
        (((r.x - pad).floor() as i32).max(0), ((r.y - pad).floor() as i32).max(0),
         ((r.x + r.w + pad).ceil() as i32).min(self.w), ((r.y + r.h + pad).ceil() as i32).min(self.h))
    }

    pub fn fill_rect(&mut self, r: Rect, c: Color) {
        let (x0, y0) = ((r.x.round() as i32).max(0), (r.y.round() as i32).max(0));
        let (x1, y1) = (((r.x + r.w).round() as i32).min(self.w), ((r.y + r.h).round() as i32).min(self.h));
        for y in y0..y1 {
            for x in x0..x1 {
                blend(&mut self.px[(y * self.w + x) as usize], c, self.alpha);
            }
        }
    }

    /// One pixel wide, just inside `r`. Without its bottom edge if `open`.
    pub fn outline(&mut self, r: Rect, c: Color, open: bool) {
        let h = if open { r.h - 1.0 } else { r.h - 2.0 };
        self.fill_rect(Rect::new(r.x, r.y, r.w, 1.0), c);
        self.fill_rect(Rect::new(r.x, r.y + 1.0, 1.0, h), c);
        self.fill_rect(Rect::new(r.x + r.w - 1.0, r.y + 1.0, 1.0, h), c);
        if !open {
            self.fill_rect(Rect::new(r.x, r.y + r.h - 1.0, r.w, 1.0), c);
        }
    }

    /// A hairline that fades out towards both ends, like the ones between the parts of the game's tooltips.
    pub fn rule(&mut self, x: f32, y: f32, w: f32, c: Color) {
        let (x0, y) = (x.round() as i32, y.round() as i32);
        if y < 0 || y >= self.h {
            return;
        }
        for i in 0..w.max(0.0) as i32 {
            let px = x0 + i;
            if px >= 0 && px < self.w {
                let edge = (i as f32).min(w - i as f32) / (w * 0.35);
                blend(&mut self.px[(y * self.w + px) as usize], c, edge.clamp(0.0, 1.0) * self.alpha);
            }
        }
    }

    /// A darkened strip without edges, to keep text readable on bright ground.
    pub fn shade(&mut self, r: Rect, c: Color) {
        for i in 0..r.h as i32 {
            let v = (i as f32 + 0.5) / r.h;
            self.rule(r.x, r.y + i as f32, r.w, c.with_alpha((c.3 as f32 * (4.0 * v * (1.0 - v)).sqrt()) as u8));
        }
    }

    /// Draw text with the top of its line at (x, y); returns the advance width.
    pub fn text(&mut self, fonts: &mut Fonts, x: f32, y: f32, text: &str, px: f32, c: Color) -> f32 {
        let baseline = (y + fonts.line(px).0).round() as i32;
        let mut pen = x;
        for ch in text.chars() {
            let Some(g) = fonts.glyph(ch, px) else { continue };
            let (gx, gy) = (pen.round() as i32 + g.dx, baseline + g.dy);
            for row in 0..g.h as i32 {
                let py = gy + row;
                if py < 0 || py >= self.h {
                    continue;
                }
                for col in 0..g.w as i32 {
                    let px = gx + col;
                    if px < 0 || px >= self.w {
                        continue;
                    }
                    let cov = g.cov[row as usize * g.w + col as usize] as f32 / 255.0;
                    if cov > 0.0 {
                        blend(&mut self.px[(py * self.w + px) as usize], c, cov * self.alpha);
                    }
                }
            }
            pen += g.adv;
        }
        pen - x
    }

    /// Text straight on the game world, readable on any ground: a soft dark edge and a shadow, no box.
    pub fn text_on_world(&mut self, fonts: &mut Fonts, x: f32, y: f32, text: &str, px: f32, c: Color) -> f32 {
        let dark = Color::rgba(0, 0, 0, (c.3 as f32 * 0.55) as u8);
        for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (1.0, 2.0)] {
            self.text(fonts, x + dx, y + dy, text, px, dark);
        }
        self.text(fonts, x, y, text, px, c)
    }

    /// Bilinear-scaled icon blit.
    pub fn image(&mut self, icon: &Icon, r: Rect) {
        let (x0, y0, x1, y1) = self.bounds(r, 0.0);
        for y in y0..y1 {
            for x in x0..x1 {
                let (u, v) = ((x as f32 + 0.5 - r.x) / r.w * icon.w as f32 - 0.5, (y as f32 + 0.5 - r.y) / r.h * icon.h as f32 - 0.5);
                let (iu, iv) = (u.floor(), v.floor());
                let (fu, fv) = (u - iu, v - iv);
                let sample = |ix: i32, iy: i32| -> [f32; 4] {
                    let (ix, iy) = (ix.clamp(0, icon.w as i32 - 1) as usize, iy.clamp(0, icon.h as i32 - 1) as usize);
                    let p = (iy * icon.w + ix) * 4;
                    let a = icon.rgba[p + 3] as f32;
                    [icon.rgba[p] as f32 * a / 255.0, icon.rgba[p + 1] as f32 * a / 255.0, icon.rgba[p + 2] as f32 * a / 255.0, a]
                };
                let (a, b, c, d) = (sample(iu as i32, iv as i32), sample(iu as i32 + 1, iv as i32), sample(iu as i32, iv as i32 + 1), sample(iu as i32 + 1, iv as i32 + 1));
                let mut o = [0f32; 4];
                for k in 0..4 {
                    o[k] = (a[k] * (1.0 - fu) + b[k] * fu) * (1.0 - fv) + (c[k] * (1.0 - fu) + d[k] * fu) * fv;
                }
                if o[3] > 0.5 {
                    let k = 255.0 / o[3];
                    blend(&mut self.px[(y * self.w + x) as usize], Color((o[0] * k) as u8, (o[1] * k) as u8, (o[2] * k) as u8, o[3] as u8), self.alpha);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_renders_with_and_without_the_games_font() {
        let with = Fonts::load();
        let without = Fonts { atlases: vec![], ..Fonts::load() };
        for mut fonts in [with, without] {
            if fonts.ttf.is_empty() {
                return;
            }
            let (w, h) = (300, 40);
            let mut buf = vec![0u32; (w * h) as usize];
            let mut c = Canvas { w, h, px: &mut buf, alpha: 1.0 };
            let adv = c.text(&mut fonts, 4.0, 4.0, "Divine ▲12% ≤ 5×", 28.0, Color::rgb(255, 255, 255));
            assert!((120.0..260.0).contains(&adv), "advance {adv}");
            assert_eq!(adv, fonts.measure("Divine ▲12% ≤ 5×", 28.0));
            let (base, line) = fonts.line(28.0);
            let rows: Vec<i32> = (0..h).filter(|y| (0..w).any(|x| c.px[(y * w + x) as usize] >> 24 > 200)).collect();
            assert!(rows[0] >= 4 && *rows.last().unwrap() <= 4 + line as i32, "rows {rows:?}");
            assert!(base > 0.6 * line && base < 0.95 * line, "baseline {base} of {line}");
        }
    }

    #[test]
    fn an_outline_touches_every_edge_pixel_once() {
        let mut buf = vec![0u32; 20 * 20];
        let mut c = Canvas { w: 20, h: 20, px: &mut buf, alpha: 1.0 };
        c.outline(Rect::new(2.0, 3.0, 10.0, 8.0), Color::rgba(255, 255, 255, 100), false);
        assert_eq!(c.px.iter().filter(|p| **p >> 24 == 100).count(), 2 * 10 + 2 * 6);
        assert_eq!(c.px.iter().filter(|p| **p != 0).count(), 32);
    }

    #[test]
    fn fading_applies_to_everything_drawn() {
        let mut fonts = Fonts::load();
        let mut buf = vec![0u32; 60 * 40];
        let mut c = Canvas { w: 60, h: 40, px: &mut buf, alpha: 0.5 };
        c.fill_rect(Rect::new(0.0, 0.0, 60.0, 20.0), Color::rgb(0, 0, 0));
        c.text(&mut fonts, 2.0, 20.0, "HH", 18.0, Color::rgb(255, 255, 255));
        c.rule(0.0, 39.0, 60.0, Color::rgb(255, 255, 255));
        assert!(c.px.iter().all(|p| (p >> 24) <= 128));
        assert_eq!(c.px[0] >> 24, 127);
        assert!(c.px[39 * 60] >> 24 < 10 && c.px[39 * 60 + 30] >> 24 > 100, "a rule fades towards its ends");
    }

    #[test]
    fn premultiplied_blend_over() {
        let mut p = 0xFF000000u32; // opaque black
        blend(&mut p, Color::rgb(255, 255, 255), 0.5);
        let g = (p >> 8) & 255;
        assert!((120..=135).contains(&g), "{g}");
        assert_eq!(p >> 24, 255);
    }
}
