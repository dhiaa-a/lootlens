//! The overlay: a click-through layered window laid exactly over the game's
//! client area, drawn on the CPU and presented with `UpdateLayeredWindow`
//! once per compositor refresh (`DwmFlush`).
//!
//! The window is excluded from screen capture (WDA_EXCLUDEFROMCAPTURE), so
//! neither OCR nor the follower ever sees our own badges. Badge positions come
//! from the follower (once per game frame); on every refresh the smoother moves
//! each badge at camera speed and eases it to the newest measurement.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use crate::config::{Config, Rates, fmt_threshold};
use crate::draw::{Canvas, Color, Fonts, Icon, Rect};
use crate::edges::Reach;
use crate::follower::ShownItem;
use crate::shared::Shared;
use crate::smart::Confidence;
use crate::smooth::{BadgeSmoother, SmoothInput};
use crate::stash::{CellMark, PanelSummary};
use crate::trade::LookupState;
use crate::util::{now_s, unix_now};
use crate::valuation::{PayKind, Payload};
use crate::win::{self, Rect4};

// the game's own colours: tooltip borders, currency names, plain text, property names
const BRONZE: Color = Color::rgb(112, 84, 48);
const GOLD: Color = Color::rgb(214, 178, 104);
const PALE: Color = Color::rgb(226, 214, 186);
const TEXT: Color = Color::rgb(214, 206, 190);
const DIM: Color = Color::rgb(158, 148, 128);
const GREY: Color = Color::rgb(136, 132, 124);
const UP: Color = Color::rgb(132, 176, 112);
const DOWN: Color = Color::rgb(204, 100, 82);
const WARN: Color = Color::rgb(208, 150, 78);

/// One family of colours, brighter with the value, so that prices read as part of the game.
fn value_color(ex: f64, div_rate: f64) -> Color {
    if div_rate > 0.0 && ex >= 10.0 * div_rate {
        Color::rgb(255, 128, 58)
    } else if div_rate > 0.0 && ex >= div_rate {
        Color::rgb(255, 200, 92)
    } else if ex >= 10.0 {
        Color::rgb(232, 200, 136)
    } else if ex >= 1.0 {
        TEXT
    } else {
        GREY
    }
}

// ----------------------------------------------------------------- window
unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn create_window() -> Option<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let class = w!("LootLensOverlay");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class, w!("LootLens overlay"), WS_POPUP, 0, 0, 1, 1, None, None, Some(hinst.into()), None,
        ).ok()
    }
}

struct Surface {
    w: i32,
    h: i32,
    hdc: HDC,
    bmp: HBITMAP,
    bits: *mut u32,
}

impl Surface {
    fn new(w: i32, h: i32) -> Option<Surface> {
        unsafe {
            let screen = GetDC(None);
            let hdc = CreateCompatibleDC(Some(screen));
            let mut bi = BITMAPINFO::default();
            bi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32,
                biCompression: BI_RGB.0, ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(hdc), &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            SelectObject(hdc, bmp.into());
            ReleaseDC(None, screen);
            (!bits.is_null()).then_some(Surface { w, h, hdc, bmp, bits: bits as *mut u32 })
        }
    }

    fn pixels(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.hdc);
            let _ = DeleteObject(self.bmp.into());
        }
    }
}

fn present(hwnd: HWND, s: &Surface, pos: (i32, i32)) {
    unsafe {
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let (dst, size, src) = (POINT { x: pos.0, y: pos.1 }, SIZE { cx: s.w, cy: s.h }, POINT { x: 0, y: 0 });
        let _ = UpdateLayeredWindow(hwnd, None, Some(&dst), Some(&size), Some(s.hdc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
    }
}

// ----------------------------------------------------------------- drawing
/// Part of a line: words in one style, the picture of a currency, or space.
enum Bit {
    Words(String, f32, Color),
    Icon(&'static str, f32),
    Space(f32),
}

/// A line, and whether a hairline separates it from the one above.
type Row = (Vec<Bit>, bool);

struct Painter<'a> {
    cv: Canvas<'a>,
    fonts: &'a mut Fonts,
    icons: &'a mut HashMap<String, Option<Icon>>,
    sh: &'a Shared,
    cfg: &'a Config,
    rates: Rates,
    k: f32, // screen height relative to 1440: the game scales its interface the same way
}

// line heights at 1440p; the game's tooltips use 28 for text and 36 for titles
const MAIN: f32 = 28.0;
const SMALL: f32 = 22.0;
const TINY: f32 = 20.0;
const TITLE_GAP: f32 = 13.0; // from the top edge of a tooltip to its title, where the edge is not seen

fn words(t: impl Into<String>, px: f32, c: Color) -> Bit {
    Bit::Words(t.into(), px, c)
}

impl<'a> Painter<'a> {
    fn new(cv: Canvas<'a>, fonts: &'a mut Fonts, icons: &'a mut HashMap<String, Option<Icon>>, sh: &'a Shared, cfg: &'a Config) -> Self {
        let k = cv.h as f32 / 1440.0;
        Painter { cv, fonts, icons, sh, cfg, rates: sh.prices.rates(), k }
    }

    fn has_icon(&mut self, key: &str) -> bool {
        if !self.icons.contains_key(key) {
            let ic = self.sh.prices.icon_path(key).and_then(|p| Icon::load(&p));
            self.icons.insert(key.to_string(), ic);
        }
        self.icons.get(key).is_some_and(|i| i.is_some())
    }

    fn fmt(&self, ex: f64) -> String {
        self.sh.prices.format_ex(ex, &self.cfg.display_unit)
    }

    fn value_color(&self, ex: f64) -> Color {
        value_color(ex, self.rates.exalted)
    }

    /// An amount with the orb it is counted in, as the game's own trade windows show it.
    fn money(&mut self, before: &str, ex: f64, px: f32) -> Vec<Bit> {
        let (num, unit) = self.sh.prices.format_parts(ex, &self.cfg.display_unit);
        let key = match unit { "div" => "divine", "ex" => "exalted", _ => "chaos" };
        let c = self.value_color(ex);
        let sign = if self.has_icon(key) { Bit::Icon(key, px) } else { words(unit, px * 0.8, GREY) };
        vec![words(format!("{before}{num}"), px, c), Bit::Space(0.18 * px), sign]
    }

    /// "240 – 900 c", or both units if they differ.
    fn range(&self, lo: f64, hi: f64) -> String {
        let unit = &self.cfg.display_unit;
        let ((a, ua), (b, ub)) = (self.sh.prices.format_parts(lo, unit), self.sh.prices.format_parts(hi, unit));
        if ua == ub { format!("{a} \u{2013} {b} {ub}") } else { format!("{a} {ua} \u{2013} {b} {ub}") }
    }

    fn row_size(&mut self, row: &[Bit]) -> (f32, f32) {
        let (mut w, mut h) = (0.0f32, 0.0f32);
        for b in row {
            match b {
                Bit::Words(t, px, _) => {
                    w += self.fonts.measure(t, px * self.k);
                    h = h.max(px * self.k);
                }
                Bit::Icon(_, px) => w += px * self.k * 0.9,
                Bit::Space(s) => w += s * self.k,
            }
        }
        (w, h)
    }

    /// Draw a line with every part on the same baseline.
    fn draw_row(&mut self, x: f32, y: f32, row: &[Bit], on_world: bool) {
        let big = row.iter().map(|b| if let Bit::Words(_, px, _) = b { px * self.k } else { 0.0 }).fold(0.0, f32::max);
        let base = y + self.fonts.line(big).0;
        let mut pen = x;
        for b in row {
            match b {
                Bit::Words(t, px, c) => {
                    let px = px * self.k;
                    let top = base - self.fonts.line(px).0;
                    pen += if on_world { self.cv.text_on_world(self.fonts, pen, top, t, px, *c) } else { self.cv.text(self.fonts, pen, top, t, px, *c) };
                }
                Bit::Icon(key, px) => {
                    let side = px * self.k * 0.9;
                    if let Some(ic) = self.icons.get(*key).and_then(|i| i.as_ref()) {
                        self.cv.image(ic, Rect::new(pen, base - 0.29 * px * self.k - side / 2.0, side, side));
                    }
                    pen += side;
                }
                Bit::Space(s) => pen += s * self.k,
            }
        }
    }

    fn rows_size(&mut self, rows: &[Row]) -> (f32, f32) {
        let (mut w, mut h) = (0.0f32, 0.0f32);
        for (row, rule) in rows {
            let s = self.row_size(row);
            w = w.max(s.0);
            h += s.1 + if *rule { 9.0 * self.k } else { 0.0 };
        }
        (w, h)
    }

    /// The game's tooltip look: near black, a bronze line, a dark gap, a second line. `open` leaves out the
    /// bottom edge, for a plate that stands on a tooltip.
    fn frame(&mut self, r: Rect, open: bool) {
        self.cv.fill_rect(r, Color::rgba(4, 4, 4, 238));
        for (inset, c) in [(0.0, BRONZE), (2.0, BRONZE.with_alpha(120))] {
            let h = r.h - if open { inset } else { 2.0 * inset };
            self.cv.outline(Rect::new(r.x + inset, r.y + inset, r.w - 2.0 * inset, h), c, open);
        }
    }

    fn draw_rows(&mut self, r: Rect, pad: f32, rows: &[Row], centered: bool) {
        let mut y = r.y + pad * 0.5;
        for (row, rule) in rows {
            if *rule {
                self.cv.rule(r.x + pad, y + 4.0 * self.k, r.w - 2.0 * pad, BRONZE);
                y += 9.0 * self.k;
            }
            let (w, h) = self.row_size(row);
            self.draw_row(if centered { r.x + (r.w - w) / 2.0 } else { r.x + pad }, y, row, false);
            y += h;
        }
    }

    /// What the hovered item is worth, on a plate that stands on the item's own tooltip like a second
    /// title bar.
    fn plate(&mut self, it: &ShownItem, pos: (f64, f64), rows: Vec<Row>) {
        let pad = 16.0 * self.k;
        let (w, h) = self.rows_size(&rows);
        let (w, h) = ((w + 2.0 * pad).round(), (h + pad).round());
        let (x0, y0) = (pos.0 as f32, pos.1 as f32);
        let side = 60.0 * self.k;
        let to = panel_of(it).unwrap_or(Reach { l: side, r: side, t: TITLE_GAP * self.k, b: 0.0 });
        let mut r = Rect::new(x0 + (it.w as f32 - w) / 2.0, y0 - to.t - h, w, h);
        let mut open = true;
        if r.y < 0.0 {
            // no room above it: beside the title instead
            let right = x0 + it.w as f32 + to.r + 4.0 * self.k;
            r.x = if right + w < self.cv.w as f32 { right } else { x0 - to.l - 4.0 * self.k - w };
            r.y = (y0 - to.t).max(0.0);
            open = false;
        }
        r.x = r.x.clamp(0.0, (self.cv.w as f32 - w).max(0.0)).round();
        r.y = r.y.round();
        self.frame(r, open);
        self.draw_rows(r, pad, &rows, true);
    }

    fn hover_price(&mut self, it: &ShownItem, pos: (f64, f64), pay: &Payload) {
        let Some(value) = pay.value_ex else { return };
        let mut rows: Vec<Row> = vec![];
        if pay.kind == PayKind::UniqueBase {
            rows.push((self.money("up to ", pay.max_ex, MAIN), false));
            let more = pay.n_candidates.saturating_sub(1);
            let name = pay.candidates.first().map_or("", |c| c.0.as_str());
            rows.push((vec![words(format!("if it is {name}{}", if more > 0 { format!(", {more} more possible") } else { String::new() }), TINY, GREY)], false));
        } else {
            let mut row = self.money(if pay.thin { "~" } else { "" }, value, MAIN);
            if pay.qty > 1 {
                row.extend([Bit::Space(14.0), words(format!("{} each", self.fmt(pay.each_ex)), SMALL, GREY)]);
            }
            // what is worth next to nothing gets a number and no more
            let matters = value >= 1.0;
            if matters && pay.change.abs() >= 10.0 {
                let up = pay.change > 0.0;
                row.extend([Bit::Space(14.0), words(format!("{}{:.0}%", if up { "\u{25b2}" } else { "\u{25bc}" }, pay.change.abs()), TINY, if up { UP } else { DOWN })]);
            }
            rows.push((row, false));
            if matters && pay.thin && !pay.note.is_empty() {
                rows.push((vec![words(pay.note.clone(), TINY, GREY)], false));
            }
        }
        self.plate(it, pos, rows);
    }

    /// What a label on the ground is worth: an extension of the label itself, same height, same lettering.
    fn floor_tag(&mut self, it: &ShownItem, pos: (f64, f64), pay: &Payload, others: &[Rect]) {
        let ex = pay.max_ex;
        let (x0, y0, w0, h0) = (pos.0 as f32, pos.1 as f32, it.w as f32, it.h as f32);
        // the label's own box, or a guess from its text where the edge is not seen
        let guess = (h0 * 2.0).min(45.0 * self.k);
        let to = panel_of(it).unwrap_or(Reach { l: 5.0 * self.k, r: 5.0 * self.k, t: (guess - h0) / 2.0, b: (guess - h0) / 2.0 });
        let h = h0 + to.t + to.b;
        let px = (h * 0.62 / self.k).clamp(18.0, 34.0);
        let row = self.money(if pay.kind == PayKind::UniqueBase { "\u{2264}" } else { "" }, ex, px);
        let (w, _) = self.row_size(&row);
        let pad = 8.0 * self.k;
        let w = w + 2.0 * pad;
        // on the right, unless that would cover another label or leave the screen and the left would not
        let (right, left) = (x0 + w0 + to.r + 1.0, x0 - to.l - 1.0 - w);
        let free = |x: f32| x >= 0.0 && x + w <= self.cv.w as f32
            && !others.iter().any(|o| x < o.x + o.w && o.x < x + w && y0 - to.t < o.y + o.h && o.y < y0 + h0 + to.b);
        let x = if !free(right) && free(left) { left } else { right };
        let r = Rect::new(x.round(), (y0 - to.t).round(), w.round(), h.round());
        self.cv.fill_rect(r, Color::rgba(0, 0, 0, 215));
        if self.rates.exalted > 0.0 && ex >= self.rates.exalted {
            self.cv.outline(r, self.value_color(ex), false);
        }
        let base = self.fonts.line(px * self.k).0;
        self.draw_row(r.x + pad, r.y + h / 2.0 + 0.29 * px * self.k - base, &row, false);
    }

    /// What similar gear is listed for. The tooltip below says what the item is, so this only says the
    /// price, how sure it is, and what it was judged by.
    fn gear_price(&mut self, it: &ShownItem, pos: (f64, f64), pay: &Payload) {
        let Some(card) = &pay.lookup else { return };
        let room = panel_of(it).map_or(520.0, |p| ((p.l + it.w as f32 + p.r) / self.k - 60.0).clamp(430.0, 640.0));
        let one = |t: String, px: f32, c: Color| -> Row { (vec![words(t, px, c)], false) };
        let mut rows: Vec<Row> = vec![];
        match &card.state {
            LookupState::Pending => {
                let left = card.due - unix_now();
                rows.push(one(if left > 1.0 { format!("price in about {left:.0} s") } else { "looking for its price\u{2026}".into() }, SMALL, GREY));
            }
            LookupState::Usual => {
                rows.push((self.money("about ", card.usual_ex.unwrap_or(0.0), MAIN), false));
                rows.push(one("ordinary rolls \u{00b7} Ctrl+C to search for one like it".into(), TINY, GREY));
            }
            LookupState::Failed(e) => rows.push(one(e.clone(), SMALL, WARN)),
            LookupState::NoListings => rows.push(one("nothing like it is listed".into(), SMALL, GREY)),
            LookupState::Ready => {
                let mut row = self.money(if card.smart.as_ref().is_some_and(|s| s.at_least) { "at least " } else { "about " }, card.avg_ex, MAIN);
                if card.high_ex > card.low_ex * 1.02 {
                    row.extend([Bit::Space(16.0), words(self.range(card.low_ex, card.high_ex), SMALL, GREY)]);
                }
                rows.push((row, false));
                if let Some(s) = &card.smart {
                    let (word, col) = match s.confidence {
                        Confidence::High => ("good match", UP),
                        Confidence::Medium => ("fair match", TEXT),
                        Confidence::Low => ("rough guess", WARN),
                    };
                    let count = format!(" \u{00b7} {} of {} stats \u{00b7} {} listed", s.matched, s.of, card.total);
                    rows.push((vec![words(word, TINY, col), words(count, TINY, GREY)], false));
                    let line = self.fit(&s.keys, TINY, room);
                    rows.push(one(line, TINY, GREY));
                } else {
                    rows.push(one(format!("{} listed \u{00b7} asking prices", card.total), TINY, GREY));
                }
            }
        }
        rows.extend(card.caution.iter().map(|c| one(c.clone(), TINY, WARN)));
        if let Some(u) = card.usual_ex.filter(|_| card.state != LookupState::Usual) {
            rows.push(one(format!("any copy of it: {}", self.fmt(u)), TINY, GREY));
        }
        self.plate(it, pos, rows);
    }

    /// As many of `parts` as fit in `room`, and how many more there are.
    fn fit(&mut self, parts: &[String], px: f32, room: f32) -> String {
        let mut line = String::new();
        for (i, p) in parts.iter().enumerate() {
            let next = if i == 0 { p.clone() } else { format!("{line} \u{00b7} {p}") };
            if i > 0 && self.fonts.measure(&next, px * self.k) > room * self.k {
                return format!("{line} +{}", parts.len() - i);
            }
            line = next;
        }
        line
    }

    /// One quiet line above the experience bar, and for a few seconds what just happened.
    fn status_line(&mut self, notes: bool) {
        let now = unix_now();
        let (feed, clip, status) = {
            let h = self.sh.hud.lock();
            (h.session.feed.iter().take(3).cloned().collect::<Vec<_>>(), h.clip.clone(), h.status.clone())
        };
        let (m1, m2) = {
            let e = self.sh.earnings.lock();
            (e.window(3600.0, now).net_ex(), e.window(7200.0, now).net_ex())
        };
        let map = self.sh.zones.lock().live(now).map_or(0.0, |r| r.value_ex);
        let mut row: Vec<Bit> = vec![];
        for (label, v, signed) in [("1 hour ", m1, true), ("2 hours ", m2, true), ("this map ", map, false)] {
            if v.abs() < 0.05 || (label == "2 hours " && (m2 - m1).abs() < 0.05) {
                continue;
            }
            if !row.is_empty() {
                row.push(Bit::Space(26.0));
            }
            let t = if signed { self.sh.prices.format_signed(v, &self.cfg.display_unit) } else { self.fmt(v) };
            row.extend([words(label, SMALL, DIM), words(t, SMALL, if v < 0.0 { DOWN } else { TEXT })]);
        }
        let mut y = self.cv.h as f32 - 48.0 * self.k;
        self.on_world(y, &row, 1.0);
        // notes stack up above it
        let mut notice = |p: &mut Self, row: &[Bit], age: f64, lasts: f64| {
            y -= (SMALL + 6.0) * p.k;
            p.on_world(y, row, ((lasts - age) / 0.8).clamp(0.0, 1.0) as f32);
        };
        let age = (now - self.sh.prices.updated_at()) / 3600.0;
        let trouble = ["OCR unavailable", "no frames"].iter().any(|t| status.starts_with(t));
        if trouble {
            notice(self, &[words(status, SMALL, WARN)], 0.0, 1.0);
        } else if self.sh.prices.updated_at() > 0.0 && age > 6.0 {
            notice(self, &[words(format!("prices are {age:.0} hours old"), SMALL, WARN)], 0.0, 1.0);
        }
        if let Some((t, at)) = clip.filter(|c| notes && now - c.1 < 12.0) {
            notice(self, &[words(t, SMALL, TEXT)], now - at, 12.0);
        }
        let from = floor_from(self.cfg, &self.rates);
        for e in feed.iter().filter(|e| e.name != "Gold" && now - e.at < 6.0 && e.value_ex.unwrap_or(0.0) >= from) {
            let ex = e.value_ex.unwrap_or(0.0);
            let mut row = vec![words(format!("{}{}", if e.qty > 1 { format!("{}\u{00d7} ", e.qty) } else { String::new() }, e.name), SMALL, TEXT), Bit::Space(10.0)];
            row.extend(self.money("", ex, SMALL));
            notice(self, &row, now - e.at, 6.0);
        }
    }

    /// Text in the middle of the screen without a box.
    fn on_world(&mut self, y: f32, row: &[Bit], alpha: f32) {
        let (w, h) = self.row_size(row);
        if row.is_empty() {
            return;
        }
        let before = std::mem::replace(&mut self.cv.alpha, alpha);
        let wide = w + 160.0 * self.k;
        self.cv.shade(Rect::new((self.cv.w as f32 - wide) / 2.0, y, wide, h), Color::rgba(0, 0, 0, 150));
        self.draw_row((self.cv.w as f32 - w) / 2.0, y, row, true);
        self.cv.alpha = before;
    }

    /// A thin frame inside every cell worth at least `thr` exalted (whole stack), with a faint glow inwards.
    fn stash_borders(&mut self, marks: &[CellMark], thr: f64) {
        for m in marks.iter().filter(|m| m.value_ex >= thr) {
            let c = self.value_color(m.value_ex.max(10.0));
            for i in 0..7 {
                let d = 2.0 + i as f32;
                self.cv.outline(Rect::new(m.x + d, m.y + d, m.size - 2.0 * d, m.size - 2.0 * d), c.with_alpha(if i == 0 { 230 } else { 78 - 12 * i }), false);
            }
        }
    }

    /// What the open tab is worth, on the empty strip below its cells: part of the stash, nothing covered.
    fn tab_value(&mut self, sum: &PanelSummary, marks: &[CellMark]) {
        if sum.priced == 0 {
            return;
        }
        let pr = &self.sh.prices;
        let (div, chaos) = pr.format_div_chaos(sum.total_ex);
        let floor = if sum.lower_bound() { "at least " } else { "" };
        let first = vec![words(format!("{floor}{div}"), MAIN, GOLD), Bit::Space(20.0), words(chaos, MAIN, TEXT)];
        let mut parts = vec![];
        if sum.total_ex > 0.0 {
            let easy: f64 = marks.iter().filter(|m| m.panel == 0 && pr.sells_easily(&m.name, m.value_ex)).map(|m| m.value_ex).sum();
            parts.push(format!("{:.0}% sells easily", (100.0 * easy / sum.total_ex).min(100.0)));
        }
        if sum.unidentified > 0 {
            parts.push(format!("{} not recognised", sum.unidentified));
        }
        if sum.unreadable > 0 {
            parts.push(format!("{} stack sizes unread", sum.unreadable));
        }
        let t = self.sh.wealth.lock().totals();
        if t.tabs > 1 {
            parts.push(format!("all {} tabs {}", t.tabs, self.fmt(t.stash_ex)));
        }
        let [stash, _] = crate::stash::layout(self.cv.w as i32, self.cv.h as i32);
        let mid = stash.x + stash.cols as f32 * stash.cell / 2.0;
        let mut y = stash.y + stash.rows as f32 * stash.cell + 14.0 * self.k;
        for row in [first, vec![words(parts.join(" \u{00b7} "), SMALL, DIM)]] {
            let (w, h) = self.row_size(&row);
            self.draw_row(mid - w / 2.0, y, &row, false);
            y += h + 2.0 * self.k;
        }
    }

    /// Everything else, only while asked for (Ctrl+Alt+I): about the open stash tab, or about the session.
    fn details(&mut self, stash: &StashView) {
        let one = |t: String, c: Color| -> Row { (vec![words(t, SMALL, c)], false) };
        let ruled = |t: String, c: Color| -> Row { (vec![words(t, SMALL, c)], true) };
        let now = unix_now();
        let unit = self.cfg.display_unit.clone();
        let pr = &self.sh.prices;
        let signed = |v: f64| pr.format_signed(v, &unit);
        let sign_col = |v: f64| if v < 0.0 { DOWN } else { TEXT };
        let count = |q: i64| if q > 1 { format!("{q}\u{00d7} ") } else { String::new() };
        let mut rows: Vec<Row> = vec![];
        let [grid, _] = crate::stash::layout(self.cv.w as i32, self.cv.h as i32);
        let at = if let Some(sum) = stash.sum.as_ref().filter(|_| stash.open) {
            rows.push((vec![words("This stash tab", MAIN, GOLD)], false));
            for (i, (name, qty, v)) in sum.top.iter().enumerate() {
                rows.push((vec![words(format!("{}{name}  ", count(*qty as i64)), SMALL, TEXT), words(self.fmt(*v), SMALL, self.value_color(*v))], i == 0));
            }
            rows.push(ruled(format!("{} items priced, {} not", sum.priced, sum.unpriced), DIM));
            if sum.max_ex > sum.total_ex * 1.05 {
                rows.push(one(format!("up to {} if look-alikes are the dearer ones", self.fmt(sum.max_ex)), DIM));
            }
            let t = self.sh.wealth.lock().totals();
            rows.push(ruled(format!("{} tabs seen: {}", t.tabs, self.fmt(t.stash_ex)), TEXT));
            rows.push(one(format!("Inventory: {}", self.fmt(t.inventory_ex)), TEXT));
            if t.change_ex.abs() >= 0.5 {
                rows.push(one(format!("{} since your last visit", signed(t.change_ex)), sign_col(t.change_ex)));
            }
            (grid.x + grid.cols as f32 * grid.cell + 24.0 * self.k, grid.y)
        } else {
            let (sess, status) = {
                let h = self.sh.hud.lock();
                (h.session.clone(), h.status.clone())
            };
            let (live, v1, v2) = {
                let z = self.sh.zones.lock();
                (z.live(now), z.value_last(3600.0, now), z.value_last(7200.0, now))
            };
            let (m1, m2) = {
                let e = self.sh.earnings.lock();
                (e.window(3600.0, now).net_ex(), e.window(7200.0, now).net_ex())
            };
            rows.push((vec![words("What you made", MAIN, GOLD)], false));
            rows.push((vec![words("1 hour  ", SMALL, DIM), words(signed(m1), SMALL, sign_col(m1)), Bit::Space(26.0), words("2 hours  ", SMALL, DIM), words(signed(m2), SMALL, sign_col(m2))], true));
            rows.push(ruled(format!("Seen on the ground: {} in 1 hour, {} in 2", self.fmt(v1), self.fmt(v2)), TEXT));
            if let Some(run) = live {
                rows.push(one(format!("{}: {} in {}, {} per hour", run.zone, self.fmt(run.value_ex), crate::zones::fmt_duration(run.seconds()), self.fmt(run.per_hour())), TEXT));
            }
            rows.push(one(format!("{} drops, {} gold", sess.drops, sess.gold), DIM));
            let min_ex = self.cfg.min_show_ex(&self.rates);
            for (i, e) in sess.feed.iter().filter(|e| e.name != "Gold" && e.value_ex.unwrap_or(0.0) >= min_ex).take(8).enumerate() {
                let v = e.value_ex.unwrap_or(0.0);
                rows.push((vec![words(format!("{}{}  ", count(e.qty as i64), e.name), SMALL, TEXT), words(self.fmt(v), SMALL, self.value_color(v))], i == 0));
            }
            let age = if pr.updated_at() > 0.0 { (now - pr.updated_at()) / 60.0 } else { 0.0 };
            rows.push(ruled(format!("{} \u{00b7} 1 divine = {:.0} exalted \u{00b7} prices {age:.0} min old", pr.league(), self.rates.exalted), DIM));
            let recording = if status.contains("recording") { " \u{00b7} saving screens for checks" } else { "" };
            rows.push(one(format!("Pricing {} in {unit}{recording}", fmt_threshold(self.cfg.min_show_value, &self.cfg.min_show_unit)), DIM));
            rows.push(one("Ctrl+Alt:  I close \u{00b7} U currency \u{00b7} M minimum \u{00b7} K gear prices \u{00b7} O options \u{00b7} L hide".into(), GREY));
            (30.0 * self.k, 330.0 * self.k)
        };
        let pad = 18.0 * self.k;
        let (w, h) = self.rows_size(&rows);
        let r = Rect::new(at.0.round(), at.1.round(), (w + 2.0 * pad).round(), (h + pad * 1.2).round());
        self.frame(r, false);
        self.draw_rows(r, pad, &rows, false);
    }

    /// A short confirmation near the top, like the name of an area you enter.
    fn toast(&mut self) {
        let Some((text, at)) = self.sh.hud.lock().toast.clone() else { return };
        let (age, lasts) = (unix_now() - at, 1.6 + text.chars().count() as f64 / 24.0);
        if age < lasts {
            let a = (age / 0.15).min((lasts - age) / 0.5).clamp(0.0, 1.0) as f32;
            self.on_world(self.cv.h as f32 * 0.15, &[words(text, 32.0, PALE)], a);
        }
    }
}

/// The box around the text we follow, if its edges were seen.
fn panel_of(it: &ShownItem) -> Option<Reach> {
    it.payload.as_ref().and_then(|p| p.reach)
}

/// Items on the ground get a tag from the value that is also worth a sound.
fn floor_from(cfg: &Config, rates: &Rates) -> f64 {
    cfg.alert_ex.max(cfg.min_show_ex(rates))
}

/// What the stash scanner last saw.
#[derive(Default)]
struct StashView {
    marks: Vec<CellMark>,
    open: bool,
    sum: Option<PanelSummary>,
}

/// The whole overlay for one moment: `items` with where they are drawn and how far they have faded in.
fn compose(p: &mut Painter, items: &[(&ShownItem, (f64, f64), f32)], stash: &StashView, details: bool) {
    let (cfg, min_ex) = (p.cfg, p.cfg.min_show_ex(&p.rates));
    p.stash_borders(&stash.marks, cfg.highlight_ex.max(min_ex));
    if let Some(sum) = stash.sum.as_ref().filter(|_| stash.open) {
        p.tab_value(sum, &stash.marks);
    }
    let mut gear = false;
    let labels: Vec<(u64, Rect)> = items.iter().filter(|i| !i.0.hover).map(|(it, pos, _)| (it.id, Rect::new(pos.0 as f32, pos.1 as f32, it.w as f32, it.h as f32))).collect();
    // labels first, so that a hovered item's price is never covered
    for hover in [false, true] {
        for (it, pos, fade) in items.iter().filter(|i| i.0.hover == hover) {
            let Some(pay) = it.payload.as_deref() else { continue };
            p.cv.alpha = *fade;
            if pay.kind == PayKind::Lookup {
                gear = true;
                p.gear_price(it, *pos, pay);
            } else if pay.kind == PayKind::Gold || pay.value_ex.is_none() || pay.max_ex < min_ex {
                continue;
            } else if hover && cfg.show_hover_badges {
                p.hover_price(it, *pos, pay);
            } else if !hover && cfg.show_ground_badges && pay.max_ex >= floor_from(cfg, &p.rates) {
                let others: Vec<Rect> = labels.iter().filter(|l| l.0 != it.id).map(|l| l.1).collect();
                p.floor_tag(it, *pos, pay, &others);
            }
        }
    }
    p.cv.alpha = 1.0;
    p.status_line(!gear);
    if details {
        p.details(stash);
    }
    p.toast();
}

/// Debug aid: write the overlay's pixels (straight alpha) so tests can composite it over a capture
/// even though the window itself is excluded from screen capture.
fn dump_surface(s: &mut Surface, path: &std::path::Path) {
    let (w, h) = (s.w as u32, s.h as u32);
    let mut raw = Vec::with_capacity((w * h * 4) as usize);
    for &p in s.pixels().iter() {
        let a = (p >> 24) as u32;
        let un = |c: u32| if a == 0 { 0 } else { ((c * 255) / a).min(255) as u8 };
        raw.extend_from_slice(&[un((p >> 16) & 255), un((p >> 8) & 255), un(p & 255), a as u8]);
    }
    if let Some(img) = image::RgbaImage::from_raw(w, h, raw) {
        let _ = img.save(path);
    }
}

/// Draw the overlay onto a saved screenshot, exactly as it would appear in the game.
pub fn render_preview(sh: &Shared, bgra: &[u8], w: i32, h: i32, items: &[ShownItem], scan: Option<&crate::stash::FrameScan>, details: bool, out: &std::path::Path) {
    let (mut fonts, mut icons) = (Fonts::load(), HashMap::new());
    let cfg = sh.cfg.read().clone();
    let mut px = vec![0u32; (w * h) as usize];
    let stash = scan.map(|s| StashView { marks: s.marks.clone(), open: s.panels[0].is_some(), sum: s.panels[0].clone() }).unwrap_or_default();
    let items: Vec<_> = items.iter().map(|i| (i, (i.x, i.y), 1.0)).collect();
    let mut p = Painter::new(Canvas { w, h, px: &mut px, alpha: 1.0 }, &mut fonts, &mut icons, sh, &cfg);
    compose(&mut p, &items, &stash, details);
    // again with everything loaded: this is what each frame costs in the game
    let t = std::time::Instant::now();
    for _ in 0..20 {
        p.cv.clear();
        compose(&mut p, &items, &stash, details);
    }
    log::info!("one frame takes {:.2} ms", t.elapsed().as_secs_f64() * 50.0);
    drop(p);
    save_over(&px, w, h, |i| [bgra[i * 4 + 2], bgra[i * 4 + 1], bgra[i * 4]], out);
}

fn save_over(px: &[u32], w: i32, h: i32, ground: impl Fn(usize) -> [u8; 3], out: &std::path::Path) {
    let mut raw = Vec::with_capacity(px.len() * 3);
    for (i, &q) in px.iter().enumerate() {
        let (a, g) = (q >> 24, ground(i));
        let ch = |c: u32, g: u8| (c + g as u32 * (255 - a) / 255).min(255) as u8;
        raw.extend_from_slice(&[ch((q >> 16) & 255, g[0]), ch((q >> 8) & 255, g[1]), ch(q & 255, g[2])]);
    }
    if let Some(img) = image::RgbImage::from_raw(w as u32, h as u32, raw) {
        let _ = img.save(out);
    }
}

/// Draw every kind of price onto one picture (design check without the game).
pub fn render_samples(sh: &Shared, out: &std::path::Path) {
    use crate::style::Style;
    use crate::trade::LookupCard;
    use crate::valuation::value_label;
    let (w, h) = (2560i32, 1440i32);
    let (mut fonts, mut icons) = (Fonts::load(), HashMap::new());
    let cfg = sh.cfg.read().clone();
    let mut px = vec![0u32; (w * h) as usize];
    let mut p = Painter::new(Canvas { w, h, px: &mut px, alpha: 1.0 }, &mut fonts, &mut icons, sh, &cfg);
    let mut n = 0;
    for (i, (name, qty, style)) in [("Divine Orb", 1, Style::STier), ("Chaos Orb", 3, Style::Other), ("Orb of Annulment", 1, Style::Other), ("Exalted Orb", 1, Style::Other),
        ("Vaal Orb", 4, Style::Other), ("Silk Robe", 1, Style::Unique), ("Temporalis", 1, Style::Unique), ("Omen of the Sovereign", 1, Style::Other)].into_iter().enumerate() {
        let Some(mut pay) = value_label(&sh.prices, name, qty, style) else { continue };
        for hover in [false, true] {
            pay.hover = hover;
            let tw = p.fonts.measure(name, if hover { 36.0 } else { 28.0 });
            let (x, y) = (60.0 + 620.0 * (i % 4) as f32, 50.0 + 230.0 * (i / 4) as f32 + if hover { 120.0 } else { 0.0 });
            let cap = if hover { 21.0 } else { 17.0 };
            if hover {
                p.frame(Rect::new(x - 60.0, y - 12.0, tw + 120.0, 44.0), false);
            } else {
                p.cv.fill_rect(Rect::new(x - 12.0, y - 5.0, tw + 24.0, 27.0), Color::rgba(0, 0, 0, 215));
            }
            let px = if hover { 36.0 } else { 28.0 };
            let base = p.fonts.line(px).0;
            p.cv.text(p.fonts, x, y + cap - base, name, px, Color::rgb(170, 158, 130));
            n += 1;
            let it = ShownItem { id: n, x: x as f64, y: y as f64, w: tw as f64, h: cap as f64, hover, payload: None };
            if hover { p.hover_price(&it, (it.x, it.y), &pay) } else { p.floor_tag(&it, (it.x, it.y), &pay, &[]) }
        }
    }
    let base = LookupCard { title: String::new(), state: LookupState::Ready, low_ex: 1.0, avg_ex: 1.0, high_ex: 1.0, total: 3377, sampled: 10,
        caution: vec!["crowded (3377 listings): asking prices race to the bottom".into()], ..Default::default() };
    let smart = |confidence, matched, at_least| Some(crate::smart::Estimate { confidence, matched, of: 5, sellers: 9, at_least,
        keys: ["30% increased Movement Speed", "life 139", "elemental resistance 83", "chaos resistance 17", "armour 1200"].map(String::from).to_vec() });
    let cards = [
        ("Heavy Belt", base.clone()),
        ("Stellar Amulet", LookupCard { low_ex: 450.0, avg_ex: 520.0, high_ex: 600.0, total: 2, sampled: 2, caution: vec!["thin market (2 listings): price unreliable".into()], ..base.clone() }),
        ("Heavy Belt", LookupCard { state: LookupState::Pending, due: unix_now() + 14.4, usual_ex: Some(1.0), caution: vec![], ..base.clone() }),
        ("Gold Ring", LookupCard { state: LookupState::Failed("the trade site wants a break: ready in 9 min".into()), caution: vec![], ..base.clone() }),
        ("Lapis Amulet", LookupCard { state: LookupState::NoListings, caution: vec![], ..base.clone() }),
        ("Gloomform", LookupCard { state: LookupState::Usual, usual_ex: Some(1.0), caution: vec![], ..base.clone() }),
        ("Monument Greaves", LookupCard { low_ex: 240.0, avg_ex: 420.0, high_ex: 900.0, total: 23, smart: smart(Confidence::High, 5, false), caution: vec![], ..base.clone() }),
        ("Foxshade", LookupCard { low_ex: 1494.0, avg_ex: 2690.0, high_ex: 2989.0, total: 8, usual_ex: Some(1.0), smart: smart(Confidence::Low, 2, true), caution: vec![], ..base.clone() }),
    ];
    for (i, (name, card)) in cards.into_iter().enumerate() {
        let (x, y) = (270.0 + 620.0 * (i % 4) as f32, 680.0 + 260.0 * (i / 4) as f32);
        let tw = p.fonts.measure(name, 36.0);
        p.frame(Rect::new(x - 176.0, y - 12.0, tw + 352.0, 60.0), false);
        let base = p.fonts.line(36.0).0;
        p.cv.text(p.fonts, x, y + 21.0 - base, name, 36.0, Color::rgb(170, 158, 130));
        let it = ShownItem { id: 0, x: x as f64, y: y as f64, w: tw as f64, h: 21.0, hover: true, payload: None };
        p.gear_price(&it, (it.x, it.y), &Payload::lookup(card));
    }
    p.status_line(true);
    drop(p);
    save_over(&px, w, h, |_| [52, 46, 38], out);
}

// ------------------------------------------------------------- render loop
pub fn overlay_thread(sh: Arc<Shared>) {
    let Some(hwnd) = create_window() else {
        log::error!("could not create the overlay window");
        return;
    };
    let exclude = sh.cfg.read().exclude_from_capture;
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, if exclude { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
    }
    sh.own_hwnds.lock().push(hwnd.0 as isize);
    log::info!("overlay window ready (excluded from capture: {exclude})");

    let mut fonts = Fonts::load();
    let mut icons: HashMap<String, Option<Icon>> = HashMap::new();
    let mut smoother = BadgeSmoother::new();
    let mut surf: Option<Surface> = None;
    let mut shown_rect: Option<Rect4> = None;
    let mut visible = false;
    let mut last_front = 0.0;
    let mut born: HashMap<u64, f64> = HashMap::new();
    let mut greeted = false;
    let dump_path = std::env::var_os("LOOTLENS_DUMP_OVERLAY").map(std::path::PathBuf::from);
    let mut last_dump = 0.0;
    let mut dump_n = 0u32;

    while !sh.stopping() {
        // keep the window responsive (display changes etc.)
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let game = *sh.game.read();
        let hidden = sh.overlay_hidden.load(Ordering::Relaxed);
        let Some(rect) = game.rect.filter(|_| game.active && !hidden) else {
            if visible {
                unsafe { let _ = ShowWindow(hwnd, SW_HIDE); }
                visible = false;
                shown_rect = None;
            }
            std::thread::sleep(Duration::from_millis(60));
            continue;
        };
        if !visible {
            unsafe { let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE); }
            visible = true;
            if !std::mem::replace(&mut greeted, true) {
                sh.hud.lock().toast("LootLens is on \u{00b7} Ctrl+Alt+I for details, O for options, L to hide");
            }
        }
        if surf.as_ref().is_none_or(|s| s.w != rect.2 || s.h != rect.3) {
            surf = Surface::new(rect.2, rect.3);
        }
        let Some(s) = surf.as_mut() else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };

        // pace to the compositor
        if unsafe { DwmFlush() }.is_err() {
            std::thread::sleep(Duration::from_millis(8));
        }

        let cfg = sh.cfg.read().clone();
        let fr = sh.frame.lock().clone();
        smoother.latency = cfg.lead_ms / 1000.0;
        let inputs: Vec<SmoothInput> = fr.items.iter().map(|i| SmoothInput { id: i.id, x: i.x, y: i.y, hover: i.hover }).collect();
        let now = now_s();
        let disp = smoother.update(now, fr.t, fr.vx, fr.vy, &inputs);
        // prices fade in within a tenth of a second instead of popping up
        born.retain(|id, _| fr.items.iter().any(|i| i.id == *id));
        let stale = now - fr.t > 0.4; // the follower stopped producing frames: don't show frozen badges
        let items: Vec<_> = fr.items.iter().filter(|_| !stale).map(|i| {
            let age = now - *born.entry(i.id).or_insert(now);
            (i, disp.get(&i.id).copied().unwrap_or((i.x, i.y)), (0.25 + age / 0.12).min(1.0) as f32)
        }).collect();
        // panels don't move, so what is drawn on the stash needs no follower
        let stash = {
            let m = sh.marks.lock();
            if m.at.is_some_and(|t| t.elapsed() < Duration::from_millis(1500)) { StashView { marks: m.items.clone(), open: m.open[0], sum: m.panels[0].clone() } } else { StashView::default() }
        };

        let (w, h) = (s.w, s.h);
        let mut p = Painter::new(Canvas { w, h, px: s.pixels(), alpha: 1.0 }, &mut fonts, &mut icons, &sh, &cfg);
        p.cv.clear();
        compose(&mut p, &items, &stash, sh.details.load(Ordering::Relaxed));
        drop(p);
        if let Some(dp) = &dump_path {
            let has_card = fr.items.iter().any(|i| i.payload.as_deref().is_some_and(|p| p.kind == PayKind::Lookup));
            if now_s() - last_dump > if has_card { 1.0 } else { 4.0 } {
                last_dump = now_s();
                dump_n += 1;
                let name = format!("{}_{dump_n:03}{}", dp.with_extension("").display(), if has_card { "_card" } else { "" });
                dump_surface(s, &std::path::PathBuf::from(name).with_extension("png"));
            }
        }

        if shown_rect != Some(rect) || now_s() - last_front > 2.0 {
            unsafe { let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), rect.0, rect.1, rect.2, rect.3, SWP_NOACTIVATE); }
            shown_rect = Some(rect);
            last_front = now_s();
        }
        present(hwnd, s, (rect.0, rect.1));
    }
    unsafe { let _ = DestroyWindow(hwnd); }
    let _ = win::beep as fn();
}
