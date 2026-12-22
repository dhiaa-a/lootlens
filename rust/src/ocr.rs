//! Windows built-in OCR (Windows.Media.Ocr).
//!
//! Windows OCR estimates one global skew per image; on busy game scenes it
//! often guesses 5-30 degrees and returns garbage. We therefore OCR thin
//! horizontal bands (a skewed band is split once and retried).

use anyhow::{Result, bail};
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::HSTRING;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OcrLine {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl OcrLine {
    #[allow(dead_code)] // used by the tests
    pub fn new(text: &str, x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { text: text.to_string(), x, y, w, h }
    }
    pub fn cx(&self) -> f32 {
        self.x as f32 + self.w as f32 / 2.0
    }
    pub fn cy(&self) -> f32 {
        self.y as f32 + self.h as f32 / 2.0
    }
}

pub struct WindowsOcr {
    engine: OcrEngine,
    pub max_dim: i32,
}

impl WindowsOcr {
    /// Every thread that uses WinRT needs an apartment first.
    pub fn init_thread() {
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
        }
    }

    pub fn new(language: &str) -> Result<Self> {
        let lang = Language::CreateLanguage(&HSTRING::from(language))?;
        if !OcrEngine::IsLanguageSupported(&lang)? {
            bail!("Windows OCR language '{language}' is not installed (Settings > Time & language > Language & region)");
        }
        let engine = OcrEngine::TryCreateFromLanguage(&lang)?;
        let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600) as i32;
        Ok(Self { engine, max_dim })
    }

    /// OCR one 8-bit grayscale image. Returns lines and the engine's skew estimate.
    pub fn recognize_gray(&self, gray: &[u8], w: i32, h: i32, words: bool) -> Result<(Vec<OcrLine>, Option<f64>)> {
        if w.max(h) > self.max_dim {
            bail!("image {w}x{h} exceeds OCR max dimension {}", self.max_dim);
        }
        let writer = DataWriter::new()?;
        writer.WriteBytes(gray)?;
        let buf = writer.DetachBuffer()?;
        let bmp = SoftwareBitmap::CreateCopyFromBuffer(&buf, BitmapPixelFormat::Gray8, w, h)?;
        let res = self.engine.RecognizeAsync(&bmp)?.get()?;
        let angle = res.TextAngle().ok().and_then(|r| r.Value().ok());
        let mut out = Vec::new();
        for line in res.Lines()? {
            let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            let mut any = false;
            for word in line.Words()? {
                let r = word.BoundingRect()?;
                if words {
                    out.push(OcrLine { text: word.Text()?.to_string(), x: r.X as i32, y: r.Y as i32, w: r.Width as i32, h: r.Height as i32 });
                    continue;
                }
                x0 = x0.min(r.X);
                y0 = y0.min(r.Y);
                x1 = x1.max(r.X + r.Width);
                y1 = y1.max(r.Y + r.Height);
                any = true;
            }
            if any {
                out.push(OcrLine {
                    text: line.Text()?.to_string(),
                    x: x0 as i32,
                    y: y0 as i32,
                    w: (x1 - x0) as i32,
                    h: (y1 - y0) as i32,
                });
            }
        }
        Ok((out, angle))
    }

    /// OCR the image in overlapping horizontal bands and merge the lines.
    pub fn recognize_bands(&self, gray: &[u8], w: i32, h: i32, band_h: i32, overlap: i32) -> Vec<OcrLine> {
        self.recognize_bands_ex(gray, w, h, band_h, overlap, false)
    }

    pub fn recognize_bands_ex(&self, gray: &[u8], w: i32, h: i32, band_h: i32, overlap: i32, words: bool) -> Vec<OcrLine> {
        let mut out = Vec::new();
        let mut y = 0;
        while y < h {
            let y0 = (y - overlap).max(0);
            let y1 = (y + band_h + overlap).min(h);
            out.extend(self.band(gray, w, y0, y1, true, words));
            y += band_h;
        }
        dedupe(out)
    }

    fn band(&self, gray: &[u8], w: i32, y0: i32, y1: i32, retry: bool, words: bool) -> Vec<OcrLine> {
        let slice = &gray[(y0 * w) as usize..(y1 * w) as usize];
        let (lines, angle) = match self.recognize_gray(slice, w, y1 - y0, words) {
            Ok(r) => r,
            Err(e) => {
                log::warn!("ocr band failed: {e}");
                return Vec::new();
            }
        };
        let shift = |ls: Vec<OcrLine>| -> Vec<OcrLine> {
            ls.into_iter().map(|mut l| { l.y += y0; l }).collect()
        };
        if let Some(a) = angle {
            if a.abs() > 0.75 {
                if !retry || y1 - y0 < 60 {
                    // Small skews still read fine (the matcher rejects junk); big ones are garbage.
                    return if a.abs() > 6.0 { Vec::new() } else { shift(lines) };
                }
                let mid = (y0 + y1) / 2;
                let ov = 12.max((y1 - y0) / 8);
                let mut v = self.band(gray, w, y0, mid + ov, false, words);
                v.extend(self.band(gray, w, mid - ov, y1, false, words));
                return v;
            }
        }
        shift(lines)
    }
}

/// Drop lines read twice in overlapping bands (keep the longer reading).
pub fn dedupe(mut lines: Vec<OcrLine>) -> Vec<OcrLine> {
    lines.sort_by_key(|l| std::cmp::Reverse(l.text.len()));
    let mut kept: Vec<OcrLine> = Vec::new();
    for ln in lines {
        let dup = kept.iter().any(|k| {
            let ix = ((ln.x + ln.w).min(k.x + k.w) - ln.x.max(k.x)).max(0) as f32;
            let iy = ((ln.y + ln.h).min(k.y + k.h) - ln.y.max(k.y)).max(0) as f32;
            let same_row = (ln.cy() - k.cy()).abs() <= 0.9 * ln.h.max(k.h) as f32;
            ix * iy > 0.5 * ((ln.w * ln.h).min(k.w * k.h)) as f32
                || (same_row && ix > 0.5 * ln.w.min(k.w) as f32)
        });
        if !dup {
            kept.push(ln);
        }
    }
    kept
}

/// Grayscale (luma) and blank the HUD regions, ready for OCR.
pub fn to_ocr_gray(bgra: &[u8], w: i32, h: i32, masks: &[[f32; 4]]) -> Vec<u8> {
    let n = (w * h) as usize;
    let mut gray = Vec::with_capacity(n);
    for px in bgra.chunks_exact(4).take(n) {
        let (b, g, r) = (px[0] as u32, px[1] as u32, px[2] as u32);
        gray.push(((29 * b + 150 * g + 77 * r) >> 8) as u8);
    }
    for m in masks {
        let (x0, y0, x1, y1) = ((m[0] * w as f32) as i32, (m[1] * h as f32) as i32, (m[2] * w as f32) as i32, (m[3] * h as f32) as i32);
        for y in y0.max(0)..y1.min(h) {
            let row = (y * w) as usize;
            gray[row + x0.max(0) as usize..row + x1.min(w) as usize].fill(0);
        }
    }
    gray
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn band_dedupe_keeps_one_reading() {
        let a = OcrLine::new("2,481 Gold", 480, 668, 80, 16);
        let b = OcrLine::new("2,481 Gold", 481, 680, 79, 15);
        let c = OcrLine::new("Chaos Orb", 560, 529, 80, 26);
        assert_eq!(dedupe(vec![a, b, c]).len(), 2);
    }
}
