//! Frame -> OCR -> matched item detections. Synchronous and pure, so the same
//! code runs in the live scanner, the `--scan` command and the tests.

use std::time::Instant;

use crate::matcher::{Detection, ItemMatcher, Kind, normalize, ratio100};
use crate::ocr::{OcrLine, WindowsOcr, to_ocr_gray};
use crate::style::label_style;

pub struct FrameResult {
    pub dets: Vec<Detection>,
    pub lines: Vec<OcrLine>,
    pub ocr_ms: f64,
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
        let lines = self.ocr.recognize_bands(&gray, w, h, band, 24.max(band / 4));
        let ocr_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let m = 6;
        let windows = ui_windows(&lines, h);
        let dets = self
            .matcher
            .detect(&lines)
            .into_iter()
            // a label cut by the window edge reads as a different, shorter name
            .filter(|d| d.line.x > m && d.line.y > m && d.line.x + d.line.w < w - m && d.line.y + d.line.h < h - m)
            // item names printed inside an open UI window (e.g. the currency exchange) are not loot on the ground
            .filter(|d| d.kind == Kind::Hover || !windows.iter().any(|r| r.contains(d.line.cx(), d.line.cy())))
            .map(|mut d| {
                d.style = label_style(bgra, w, h, d.line.x, d.line.y, d.line.w, d.line.h);
                d
            })
            .collect();
        FrameResult { dets, lines, ocr_ms }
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

/// A rectangle in frame pixels.
#[derive(Clone, Copy, Debug)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

/// Open UI windows that print item names as text, found by their title. Geometry measured on a
/// real 1440p frame (window 1042 x 1140, title centred near its top), scaled by screen height.
pub fn ui_windows(lines: &[crate::ocr::OcrLine], h: i32) -> Vec<Area> {
    let s = h as f32 / 1440.0;
    lines.iter()
        .filter(|l| l.w as f32 > 120.0 * s && ratio100(&normalize(&l.text), "currency exchange") >= 85.0)
        .map(|t| Area { x: t.cx() - 521.0 * s, y: t.y as f32 - 15.0 * s, w: 1042.0 * s, h: 1140.0 * s })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::OcrLine;

    #[test]
    fn currency_exchange_window_is_found_and_scaled() {
        // title as OCR'd on the real frame: x=679 y=163 w=313 h=25 at 1440p
        let a = ui_windows(&[OcrLine::new("CURRENCY EXCHANGE", 679, 163, 313, 25), OcrLine::new("Chaos Orb", 416, 311, 102, 19)], 1440);
        assert_eq!(a.len(), 1);
        assert!(a[0].contains(467.0, 320.0)); // the "Chaos Orb" row inside the window
        assert!(!a[0].contains(1500.0, 700.0)); // a ground label elsewhere
        let a2 = ui_windows(&[OcrLine::new("CURRENCY EXCHANGE", 509, 122, 235, 19)], 1080);
        assert!((a2[0].w - 781.5).abs() < 0.1);
        assert!(ui_windows(&[OcrLine::new("Currency in room", 100, 100, 200, 20)], 1440).is_empty());
    }
}
