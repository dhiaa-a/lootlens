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
    /// Widest space between two of its words, in pixels.
    pub gap: i32,
}

impl OcrLine {
    #[allow(dead_code)] // used by the tests
    pub fn new(text: &str, x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { text: text.to_string(), x, y, w, h, gap: 0 }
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

    /// Reads the game's English text: with US English if Windows has it, else any English, else any language in Latin letters.
    pub fn new() -> Result<Self> {
        let us = Language::CreateLanguage(&HSTRING::from("en-US"))?;
        let lang = if OcrEngine::IsLanguageSupported(&us)? { us } else {
            let known: Vec<Language> = OcrEngine::AvailableRecognizerLanguages()?.into_iter().collect();
            let tag = |l: &Language| l.LanguageTag().map(|t| t.to_string()).unwrap_or_default();
            let latin = |l: &&Language| l.Script().is_ok_and(|s| s == "Latn");
            match known.iter().find(|l| tag(l).starts_with("en")).or_else(|| known.iter().find(latin)) {
                Some(l) => l.clone(),
                None => bail!("add English in Windows Settings > Time & language > Language & region, then restart LootLens"),
            }
        };
        log::info!("reading text with Windows OCR ({})", lang.LanguageTag()?);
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
            let mut gap = 0f32;
            for word in line.Words()? {
                let r = word.BoundingRect()?;
                if words {
                    out.push(OcrLine { text: word.Text()?.to_string(), x: r.X as i32, y: r.Y as i32, w: r.Width as i32, h: r.Height as i32, gap: 0 });
                    continue;
                }
                if any {
                    gap = gap.max(r.X - x1);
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
                    gap: gap as i32,
                });
            }
        }
        Ok((out, angle))
    }

    /// Read one line again, enlarged, with `pad` pixels more on the left (where a lost "20X" is). Words that stand
    /// apart belong to different labels and come back as separate lines.
    pub fn read_closer(&self, gray: &[u8], w: i32, h: i32, l: &OcrLine, pad: i32) -> Vec<OcrLine> {
        const Z: i32 = 2;
        let (x0, y0) = ((l.x - pad).max(0), (l.y - l.h / 3).max(0));
        let (x1, y1) = ((l.x + l.w + pad / 4).min(w - 1), (l.y + l.h + l.h / 3).min(h - 1));
        let (cw, ch) = ((x1 - x0) * Z, (y1 - y0) * Z);
        if cw < 40 || ch < 20 || cw > self.max_dim {
            return vec![];
        }
        let at = |x: i32, y: i32| gray[(y * w + x) as usize] as u32;
        let mut crop = Vec::with_capacity((cw * ch) as usize);
        for y in 0..ch {
            for x in 0..cw {
                let (px, py, fx, fy) = (x0 + x / Z, y0 + y / Z, (x % Z) as u32, (y % Z) as u32);
                let z = Z as u32;
                let row = |y: i32| at(px, y) * (z - fx) + at(px + 1, y) * fx;
                crop.push(((row(py) * (z - fy) + row(py + 1) * fy) / (z * z)) as u8);
            }
        }
        let Ok((mut words, _)) = self.recognize_gray(&crop, cw, ch, true) else { return vec![] };
        for r in &mut words {
            (r.x, r.y, r.w, r.h) = (x0 + r.x / Z, y0 + r.y / Z, r.w / Z, r.h / Z);
        }
        join_words(words, l.h)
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

/// Words of one row -> one line per label. Spaces inside a label are about 0.45 of the letter height, between
/// neighbouring labels about 0.9.
pub fn join_words(mut words: Vec<OcrLine>, h: i32) -> Vec<OcrLine> {
    words.sort_by_key(|r| r.x);
    let mut out: Vec<OcrLine> = Vec::new();
    for r in words {
        match out.last_mut() {
            Some(l) if ((r.x - l.x - l.w) as f32) < LABEL_GAP * h as f32 => {
                let (y, bottom) = (l.y.min(r.y), (l.y + l.h).max(r.y + r.h));
                l.text = format!("{} {}", l.text, r.text);
                (l.w, l.y, l.h) = (r.x + r.w - l.x, y, bottom - y);
            }
            _ => out.push(r),
        }
    }
    out
}
pub const LABEL_GAP: f32 = 0.7;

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
    fn neighbouring_labels_are_separate_lines() {
        // word boxes of a real pile
        let w = |t: &str, x: i32, end: i32| OcrLine::new(t, x, 651, end - x, 23);
        let row = vec![w("SOUL", 1595, 1664), w("20X", 1364, 1402), w("CHAOS", 1412, 1502), w("ORB", 1513, 1565), w("CORE", 1675, 1744), w("OF", 1755, 1787), w("TICABA", 1797, 1891)];
        let t: Vec<String> = join_words(row, 23).into_iter().map(|l| l.text).collect();
        assert_eq!(t, ["20X CHAOS ORB", "SOUL CORE OF TICABA"]);
    }

    #[test]
    fn band_dedupe_keeps_one_reading() {
        let a = OcrLine::new("2,481 Gold", 480, 668, 80, 16);
        let b = OcrLine::new("2,481 Gold", 481, 680, 79, 15);
        let c = OcrLine::new("Chaos Orb", 560, 529, 80, 26);
        assert_eq!(dedupe(vec![a, b, c]).len(), 2);
    }
}
