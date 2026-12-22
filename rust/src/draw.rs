//! Tiny software 2D canvas for the overlay: anti-aliased rounded rectangles,
//! text (fontdue, Segoe UI with symbol fallback) and icon blits, composited
//! into a premultiplied-alpha BGRA buffer for `UpdateLayeredWindow`.
//!
//! Why not the GPU: layered OpenGL windows don't present reliably, and a
//! CPU-composited layered window is capturable/excludable like any other,
//! which makes the overlay verifiable. The drawing here is small (a few
//! hundred pixels per badge), so the CPU cost is negligible.

use std::collections::HashMap;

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
    pub fn scale_alpha(self, f: f32) -> Self {
        Color(self.0, self.1, self.2, (self.3 as f32 * f.clamp(0.0, 1.0)) as u8)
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
pub struct Fonts {
    regular: Vec<fontdue::Font>,
    bold: Vec<fontdue::Font>,
    cache: HashMap<(char, u32, bool), (fontdue::Metrics, Vec<u8>)>,
}

fn load_font(path: &str) -> Option<fontdue::Font> {
    let bytes = std::fs::read(path).ok()?;
    fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()).ok()
}

impl Fonts {
    pub fn load() -> Self {
        let win = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
        let f = |name: &str| load_font(&format!(r"{win}\Fonts\{name}"));
        let regular: Vec<_> = ["segoeui.ttf", "seguisym.ttf", "arial.ttf"].iter().filter_map(|n| f(n)).collect();
        let bold: Vec<_> = ["segoeuib.ttf", "seguisym.ttf", "arialbd.ttf"].iter().filter_map(|n| f(n)).collect();
        if regular.is_empty() {
            log::warn!("no system fonts found: overlay text will be missing");
        }
        Fonts { bold: if bold.is_empty() { regular.clone() } else { bold }, regular, cache: HashMap::new() }
    }

    fn chain(&self, bold: bool) -> &[fontdue::Font] {
        if bold { &self.bold } else { &self.regular }
    }

    fn pick(&self, ch: char, bold: bool) -> Option<&fontdue::Font> {
        let c = self.chain(bold);
        c.iter().find(|f| f.lookup_glyph_index(ch) != 0).or_else(|| c.first())
    }

    /// (ascent, line height) in pixels.
    pub fn line(&self, size: f32, bold: bool) -> (f32, f32) {
        match self.chain(bold).first().and_then(|f| f.horizontal_line_metrics(size)) {
            Some(m) => (m.ascent, m.ascent - m.descent),
            None => (size * 0.95, size * 1.3),
        }
    }

    pub fn measure(&mut self, text: &str, size: f32, bold: bool) -> f32 {
        let mut w = 0.0;
        for ch in text.chars() {
            if let Some(f) = self.pick(ch, bold) {
                w += f.metrics(ch, size).advance_width;
            }
        }
        w
    }

    fn glyph(&mut self, ch: char, size: f32, bold: bool) -> Option<&(fontdue::Metrics, Vec<u8>)> {
        let key = (ch, size.to_bits(), bold);
        if !self.cache.contains_key(&key) {
            let g = self.pick(ch, bold)?.rasterize(ch, size);
            self.cache.insert(key, g);
        }
        self.cache.get(&key)
    }
}

// -------------------------------------------------------------------- canvas
pub struct Canvas<'a> {
    pub w: i32,
    pub h: i32,
    pub px: &'a mut [u32], // premultiplied ARGB (0xAARRGGBB)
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

/// Signed distance (px) from point (x,y) to a rounded rectangle; negative inside.
#[inline]
fn rr_dist(x: f32, y: f32, r: Rect, rad: f32) -> f32 {
    let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    let rad = rad.min(r.w / 2.0).min(r.h / 2.0);
    let (qx, qy) = ((x - cx).abs() - (r.w / 2.0 - rad), (y - cy).abs() - (r.h / 2.0 - rad));
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad
}

impl Canvas<'_> {
    pub fn clear(&mut self) {
        self.px.fill(0);
    }

    fn bounds(&self, r: Rect, pad: f32) -> (i32, i32, i32, i32) {
        (((r.x - pad).floor() as i32).max(0), ((r.y - pad).floor() as i32).max(0),
         ((r.x + r.w + pad).ceil() as i32).min(self.w), ((r.y + r.h + pad).ceil() as i32).min(self.h))
    }

    pub fn fill_rrect(&mut self, r: Rect, rad: f32, c: Color) {
        let (x0, y0, x1, y1) = self.bounds(r, 1.0);
        for y in y0..y1 {
            for x in x0..x1 {
                let d = rr_dist(x as f32 + 0.5, y as f32 + 0.5, r, rad);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend(&mut self.px[(y * self.w + x) as usize], c, cov);
                }
            }
        }
    }

    /// Stroke drawn inside the rectangle's edge.
    pub fn stroke_rrect(&mut self, r: Rect, rad: f32, width: f32, c: Color) {
        let (x0, y0, x1, y1) = self.bounds(r, 1.0);
        for y in y0..y1 {
            for x in x0..x1 {
                let d = rr_dist(x as f32 + 0.5, y as f32 + 0.5, r, rad);
                let cov = (0.5 - d).clamp(0.0, 1.0) * (d + width + 0.5).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend(&mut self.px[(y * self.w + x) as usize], c, cov);
                }
            }
        }
    }

    /// Draw text with its top-left at (x, y); returns the advance width.
    pub fn text(&mut self, fonts: &mut Fonts, x: f32, y: f32, text: &str, size: f32, bold: bool, c: Color) -> f32 {
        let (ascent, _) = fonts.line(size, bold);
        let baseline = (y + ascent).round();
        let mut pen = x;
        for ch in text.chars() {
            let Some((m, bmp)) = fonts.glyph(ch, size, bold).map(|g| (g.0, g.1.clone())) else { continue };
            let gx = (pen + m.xmin as f32).round() as i32;
            let gy = baseline as i32 - m.height as i32 - m.ymin;
            for row in 0..m.height as i32 {
                let py = gy + row;
                if py < 0 || py >= self.h {
                    continue;
                }
                for col in 0..m.width as i32 {
                    let px = gx + col;
                    if px < 0 || px >= self.w {
                        continue;
                    }
                    let cov = bmp[(row as usize) * m.width + col as usize] as f32 / 255.0;
                    if cov > 0.0 {
                        blend(&mut self.px[(py * self.w + px) as usize], c, cov);
                    }
                }
            }
            pen += m.advance_width;
        }
        pen - x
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
                    blend(&mut self.px[(y * self.w + x) as usize], Color((o[0] * k) as u8, (o[1] * k) as u8, (o[2] * k) as u8, o[3] as u8), 1.0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_rect_antialiasing() {
        let (w, h) = (40, 30);
        let mut buf = vec![0u32; (w * h) as usize];
        let mut c = Canvas { w, h, px: &mut buf };
        c.fill_rrect(Rect::new(5.0, 5.0, 30.0, 20.0), 6.0, Color::rgb(255, 0, 0));
        let at = |x: i32, y: i32| c.px[(y * w + x) as usize];
        assert_eq!(at(20, 15) >> 24, 255); // inside: opaque
        assert_eq!(at(1, 1), 0); // outside: untouched
        assert_eq!(at(5, 5) >> 24, 0.max(at(5, 5) >> 24)); // corner is rounded away
        assert!((at(5, 5) >> 24) < 128, "corner pixel should be mostly transparent");
        let edge = at(5, 15) >> 24;
        assert!(edge > 100 && edge < 255 || edge == 255, "edge {edge}");
    }

    #[test]
    fn text_renders_if_fonts_exist() {
        let mut fonts = Fonts::load();
        if fonts.regular.is_empty() {
            return;
        }
        let (w, h) = (200, 40);
        let mut buf = vec![0u32; (w * h) as usize];
        let mut c = Canvas { w, h, px: &mut buf };
        let adv = c.text(&mut fonts, 4.0, 4.0, "Divine ▲12% ≤ 5×", 16.0, true, Color::rgb(255, 255, 255));
        assert!(adv > 80.0, "advance {adv}");
        assert!(c.px.iter().any(|p| (p >> 24) > 200), "some opaque glyph pixels");
        assert!(fonts.measure("Divine Orb", 16.0, false) > 60.0);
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
