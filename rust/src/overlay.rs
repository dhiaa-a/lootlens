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
use crate::follower::ShownItem;
use crate::shared::Shared;
use crate::smart::Confidence;
use crate::smooth::{BadgeSmoother, SmoothInput};
use crate::trade::LookupState;
use crate::util::{now_s, unix_now};
use crate::valuation::{PayKind, Payload};
use crate::win::{self, Rect4};

const GOLD: Color = Color::rgb(232, 184, 74);
const WHITE: Color = Color::rgb(240, 236, 226);
const DIM: Color = Color::rgb(165, 160, 150);
const GREY: Color = Color::rgb(120, 120, 130);
const UP: Color = Color::rgb(110, 210, 120);
const DOWN: Color = Color::rgb(235, 95, 85);
const WARN: Color = Color::rgb(240, 170, 70);

fn tier_color(ex: f64, div_rate: f64) -> Color {
    if div_rate > 0.0 && ex >= 10.0 * div_rate {
        Color::rgb(255, 106, 61) // chase
    } else if div_rate > 0.0 && ex >= div_rate {
        Color::rgb(242, 184, 75) // divine+
    } else if ex >= 50.0 {
        Color::rgb(183, 125, 255)
    } else if ex >= 10.0 {
        Color::rgb(87, 169, 255)
    } else if ex >= 1.0 {
        Color::rgb(232, 228, 218)
    } else {
        Color::rgb(138, 138, 138)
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
struct Painter<'a> {
    cv: Canvas<'a>,
    fonts: &'a mut Fonts,
    icons: &'a mut HashMap<String, Option<Icon>>,
    sh: &'a Shared,
    cfg: &'a Config,
    rates: Rates,
}

const F_MAIN: f32 = 15.5; // badge value
const F_SMALL: f32 = 11.0;
const F_TITLE: f32 = 13.0;

impl Painter<'_> {
    fn width(&mut self, t: &str, size: f32, bold: bool) -> f32 {
        self.fonts.measure(t, size, bold)
    }
    fn line_h(&self, size: f32, bold: bool) -> f32 {
        self.fonts.line(size, bold).1
    }
    fn icon(&mut self, key: &str) -> Option<&Icon> {
        if !self.icons.contains_key(key) {
            let ic = self.sh.prices.icon_path(key).and_then(|p| Icon::load(&p));
            self.icons.insert(key.to_string(), ic);
        }
        self.icons.get(key).and_then(|i| i.as_ref())
    }

    fn badge(&mut self, it: &ShownItem, pos: (f64, f64)) {
        let Some(pay) = it.payload.as_deref() else { return };
        if pay.kind == PayKind::Lookup {
            return self.lookup_card(it, pos, pay);
        }
        let Some(value) = pay.value_ex else { return };
        let unid = pay.kind == PayKind::UniqueBase;
        let shown_ex = if unid { pay.max_ex } else { value };
        let (mut num, unit) = self.sh.prices.format_parts(shown_ex, &self.cfg.display_unit);
        if unid {
            num = format!("≤ {num}");
        } else if pay.thin {
            num = format!("~{num}");
        }
        let sub = if unid {
            let more = pay.n_candidates.saturating_sub(1);
            Some(format!("{}{}", pay.candidates.first().map_or("", |c| c.0.as_str()), if more > 0 { format!(" +{more} more") } else { String::new() }))
        } else if pay.qty > 1 {
            let (en, eu) = self.sh.prices.format_parts(pay.each_ex, &self.cfg.display_unit);
            Some(format!("{}×  ·  {en} {eu} each{}", pay.qty, if pay.thin { " · thin data" } else { "" }))
        } else if pay.thin && !pay.note.is_empty() {
            Some(pay.note.clone())
        } else {
            None
        };
        let trend = (pay.change.abs() >= 10.0).then(|| format!("{}{:.0}%", if pay.change > 0.0 { "▲" } else { "▼" }, pay.change.abs()));
        let tier = tier_color(shown_ex, self.rates.exalted);
        let hot = shown_ex >= self.cfg.highlight_ex;

        let has_icon = self.icon(match unit { "div" => "divine", "ex" => "exalted", _ => "chaos" }).is_some();
        let (asc_m, h_m) = self.fonts.line(F_MAIN, true);
        let h_s = self.line_h(F_SMALL, false);
        let ih = asc_m * 0.95;
        let w_num = self.width(&num, F_MAIN, true);
        let w_unit = self.width(unit, F_SMALL, false);
        let mut main_w = w_num + 4.0 + if has_icon { ih } else { w_unit };
        if let Some(t) = &trend {
            main_w += 6.0 + self.width(t, F_SMALL, false);
        }
        let sub_w = sub.as_ref().map_or(0.0, |t| self.width(t, F_SMALL, false));
        let (pad_l, pad_r) = (10.0, 8.0);
        let bw = main_w.max(sub_w) + pad_l + pad_r;
        let bh = h_m + 6.0 + sub.as_ref().map_or(0.0, |_| h_s);

        let gap = (14.0f32).max(it.h as f32 * 0.8);
        let (lx, ly) = (pos.0 as f32, pos.1 as f32);
        let mut x = lx + it.w as f32 + gap;
        if x + bw > self.cv.w as f32 - 4.0 {
            x = lx - bw - gap;
        }
        let y = ly + it.h as f32 / 2.0 - bh / 2.0;
        let r = Rect::new(x, y, bw, bh);

        self.cv.fill_rrect(r, 6.0, Color::rgba(16, 14, 11, 238));
        self.cv.stroke_rrect(r, 6.0, if hot { 2.0 } else { 1.0 }, tier.with_alpha(if hot { 235 } else { 120 }));
        self.cv.fill_rrect(Rect::new(r.x + 1.5, r.y + 5.0, 3.0, bh - 10.0), 1.0, tier);
        if pay.hover {
            self.cv.stroke_rrect(Rect::new(r.x + 3.0, r.y + 3.0, bw - 6.0, bh - 6.0), 4.0, 1.0, Color::rgba(255, 255, 255, 60));
        }
        let top = r.y + 3.0;
        let mut cx = r.x + pad_l;
        self.cv.text(self.fonts, cx, top, &num, F_MAIN, true, tier);
        cx += w_num + 4.0;
        let small_dy = top + (h_m - h_s) / 2.0 + 1.0;
        let key = match unit { "div" => "divine", "ex" => "exalted", _ => "chaos" };
        if has_icon {
            let icon_rect = Rect::new(cx, top + (h_m - ih) / 2.0, ih, ih);
            let ic = self.icons.get(key).and_then(|i| i.as_ref()).unwrap();
            self.cv.image(ic, icon_rect);
            cx += ih;
        } else {
            self.cv.text(self.fonts, cx, small_dy, unit, F_SMALL, false, DIM);
            cx += w_unit;
        }
        if let Some(t) = trend {
            self.cv.text(self.fonts, cx + 6.0, small_dy, &t, F_SMALL, false, if pay.change > 0.0 { UP } else { DOWN });
        }
        if let Some(t) = sub {
            self.cv.text(self.fonts, r.x + pad_l, top + h_m, &t, F_SMALL, false, DIM);
        }
    }

    fn lookup_card(&mut self, it: &ShownItem, pos: (f64, f64), pay: &Payload) {
        let Some(card) = &pay.lookup else { return };
        let prices = &self.sh.prices;
        let fmt = |ex: f64| {
            let (n, u) = prices.format_parts(ex, &self.cfg.display_unit);
            format!("{n} {u}")
        };
        // (text, size, bold, colour, gap above)
        let mut rows: Vec<(String, f32, bool, Color, f32)> = vec![(card.title.clone(), F_TITLE, true, GOLD, 0.0)];
        match &card.state {
            LookupState::Pending => {
                let left = card.due - crate::util::unix_now();
                let text = if left > 1.0 { format!("in line for the trade site, about {left:.0} s") } else { "looking up listings…".into() };
                rows.push((text, F_SMALL, false, DIM, 3.0));
            }
            LookupState::Usual => {
                let ex = card.usual_ex.unwrap_or(0.0);
                rows.push((format!("about {}", fmt(ex)), F_MAIN, true, tier_color(ex, self.rates.exalted), 3.0));
                rows.push(("any copy (poe.ninja), ordinary rolls".into(), F_SMALL, false, WHITE, 1.0));
                rows.extend(card.caution.iter().map(|c| (format!("⚠ {c}"), F_SMALL, false, WARN, 2.0)));
                rows.push(("Ctrl+C: search for one like it".into(), F_SMALL, false, DIM, 1.0));
            }
            LookupState::Failed(e) => rows.push((e.clone(), F_SMALL, false, DOWN, 3.0)),
            LookupState::NoListings => {
                rows.push(("no listings found".into(), F_SMALL, false, DIM, 3.0));
                rows.extend(card.caution.iter().map(|c| (format!("⚠ {c}"), F_SMALL, false, WARN, 2.0)));
            }
            LookupState::Ready if card.smart.is_some() => {
                let s = card.smart.as_ref().unwrap();
                rows.push((format!("{} {}", if s.at_least { "at least" } else { "about" }, fmt(card.avg_ex)), F_MAIN, true, tier_color(card.avg_ex, self.rates.exalted), 3.0));
                rows.push((format!("sells fast {}  ·  up to {}", fmt(card.low_ex), fmt(card.high_ex)), F_SMALL, false, WHITE, 1.0));
                let (word, col) = match s.confidence {
                    Confidence::High => ("good match", UP),
                    Confidence::Medium => ("fair match", WHITE),
                    Confidence::Low => ("rough guess", WARN),
                };
                rows.push((format!("{word}: {} of {} stats, {} listed", s.matched, s.of, card.total), F_SMALL, false, col, 1.0));
                // what it was judged by, a few per line
                let mut line = String::new();
                for k in &s.keys {
                    if !line.is_empty() && line.chars().count() + k.chars().count() > 44 {
                        rows.push((std::mem::take(&mut line), F_SMALL, false, DIM, 1.0));
                    }
                    if !line.is_empty() {
                        line += " · ";
                    }
                    line += k;
                }
                rows.push((line, F_SMALL, false, DIM, 1.0));
                rows.extend(card.caution.iter().map(|c| (format!("⚠ {c}"), F_SMALL, false, WARN, 2.0)));
            }
            LookupState::Ready => {
                rows.push((format!("avg {}", fmt(card.avg_ex)), F_MAIN, true, tier_color(card.avg_ex, self.rates.exalted), 3.0));
                rows.push((format!("low {}  ·  high {}", fmt(card.low_ex), fmt(card.high_ex)), F_SMALL, false, WHITE, 1.0));
                let sampled = if card.sampled < card.total { format!(" (cheapest {})", card.sampled) } else { String::new() };
                rows.push((format!("{} listings{sampled} · asking prices", card.total), F_SMALL, false, DIM, 1.0));
                for c in &card.caution {
                    rows.push((format!("⚠ {c}"), F_SMALL, false, WARN, 2.0));
                }
            }
        }
        if let Some(u) = card.usual_ex.filter(|_| card.state != LookupState::Usual) {
            rows.push((format!("any copy: {} (poe.ninja)", fmt(u)), F_SMALL, false, DIM, 2.0));
        }
        let mut w = 0.0f32;
        let mut h = 10.0f32;
        for (t, sz, b, _, gap) in &rows {
            w = w.max(self.fonts.measure(t, *sz, *b));
            h += self.fonts.line(*sz, *b).1 + gap;
        }
        w += 20.0;
        let (lx, ly) = (pos.0 as f32, pos.1 as f32);
        let mut x = lx + it.w as f32 + card.extra_r + 14.0;
        if x + w > self.cv.w as f32 - 4.0 {
            x = (lx - card.extra_l - w - 14.0).max(4.0);
        }
        let r = Rect::new(x, ly, w, h);
        self.cv.fill_rrect(r, 7.0, Color::rgba(14, 12, 10, 244));
        self.cv.stroke_rrect(r, 7.0, 1.5, GOLD.with_alpha(170));
        let mut y = r.y + 5.0;
        for (t, sz, b, c, gap) in rows {
            y += gap;
            self.cv.text(self.fonts, r.x + 10.0, y, &t, sz, b, c);
            y += self.fonts.line(sz, b).1;
        }
    }

    fn hud(&mut self) {
        let (sess, zone, status, clip) = {
            let h = self.sh.hud.lock();
            (h.session.clone(), h.zone.clone(), h.status.clone(), h.clip.clone())
        };
        let pr = &self.sh.prices;
        let min_ex = self.cfg.min_show_ex(&self.rates);
        let unit = &self.cfg.display_unit;
        let mut lines: Vec<(String, Color, f32, bool)> = vec![
            ("LootLens".into(), GOLD, 15.0, true),
            (format!("{} · 1 div = {:.0} ex", pr.league(), self.rates.exalted), DIM, 13.0, false),
        ];
        let now = unix_now();
        let (live, v1, v2) = {
            let z = self.sh.zones.lock();
            (z.live(now), z.value_last(3600.0, now), z.value_last(7200.0, now))
        };
        let (m1, m2) = {
            let e = self.sh.earnings.lock();
            (e.window(3600.0, now).net_ex(), e.window(7200.0, now).net_ex())
        };
        let col = |v: f64| if v > 0.0 { UP } else if v < 0.0 { DOWN } else { DIM };
        lines.push((format!("Made  {} in 1 h", pr.format_signed(m1, unit)), col(m1), 17.0, true));
        lines.push((format!("Made  {} in 2 h", pr.format_signed(m2, unit)), col(m2), 14.0, true));
        if let Some(run) = live {
            lines.push((format!("Map  {} · {} · {} ({}/h)", run.zone, crate::zones::fmt_duration(run.seconds()),
                                pr.format_ex(run.value_ex, unit), pr.format_ex(run.per_hour(), unit)), DIM, 13.0, false));
        } else if let Some(z) = zone {
            lines.push((format!("Zone: {z}"), DIM, 13.0, false));
        }
        lines.push((format!("Seen on the ground  1 h {} · 2 h {}", pr.format_ex(v1, unit), pr.format_ex(v2, unit)), DIM, 13.0, false));
        lines.push((format!("Drops {}   Gold {}", sess.drops, sess.gold), DIM, 13.0, false));
        for ev in sess.feed.iter().filter(|e| e.name != "Gold" && e.value_ex.unwrap_or(0.0) >= min_ex).take(7) {
            let val = ev.value_ex.map_or("?".into(), |v| pr.format_ex(v, unit));
            let hot = ev.value_ex.is_some_and(|v| v >= self.cfg.highlight_ex);
            let qty = if ev.qty > 1 { format!("{}× ", ev.qty) } else { String::new() };
            lines.push((format!("  {qty}{}  {val}", ev.name), if hot { GOLD } else { DIM }, 13.0, false));
        }
        if let Some((t, _)) = clip.filter(|c| unix_now() - c.1 < 12.0) {
            lines.push((format!("Ctrl+C: {t}"), GOLD, 13.0, false));
        }
        let age = if pr.updated_at() > 0.0 { (unix_now() - pr.updated_at()) / 60.0 } else { 0.0 };
        lines.push((format!("{status} · prices {age:.0}m old"), GREY, 13.0, false));
        lines.push((format!("Showing {} · in {}", fmt_threshold(self.cfg.min_show_value, &self.cfg.min_show_unit), unit), DIM, 13.0, false));
        lines.push(("Ctrl+Alt+  U unit · M min · [ ] lead · K lookup · O options · L hide".into(), GREY, 13.0, false));

        let mut w = 0.0f32;
        let mut h = 12.0f32;
        for (t, _, sz, b) in &lines {
            w = w.max(self.fonts.measure(t, *sz, *b));
            h += self.fonts.line(*sz, *b).1 + 1.0;
        }
        let r = Rect::new(self.cv.w as f32 * self.cfg.hud_x, self.cv.h as f32 * self.cfg.hud_y, w + 20.0, h);
        self.cv.fill_rrect(r, 6.0, Color::rgba(10, 10, 14, 185));
        self.cv.stroke_rrect(r, 6.0, 1.0, GOLD.with_alpha(120));
        let mut y = r.y + 6.0;
        for (t, c, sz, b) in lines {
            self.cv.text(self.fonts, r.x + 10.0, y, &t, sz, b, c);
            y += self.fonts.line(sz, b).1 + 1.0;
        }
    }

    /// A glowing border around every cell worth at least `thr` exalted (whole stack).
    fn stash_borders(&mut self, marks: &[crate::stash::CellMark], thr: f64) {
        for m in marks.iter().filter(|m| m.value_ex >= thr) {
            let c = tier_color(m.value_ex, self.rates.exalted);
            let r = Rect::new(m.x + 1.5, m.y + 1.5, m.size - 3.0, m.size - 3.0);
            self.cv.stroke_rrect(r, 5.0, 6.0, c.with_alpha(55)); // soft glow
            self.cv.stroke_rrect(r, 5.0, 2.5, c);
        }
    }

    /// What the open stash tab is worth, beside the grid (the HUD is hidden while the stash is open).
    fn wealth_panel(&mut self, sum: &crate::stash::PanelSummary, marks: &[crate::stash::CellMark]) {
        let pr = &self.sh.prices;
        let (div, chaos) = pr.format_div_chaos(sum.total_ex);
        let easy: f64 = marks.iter().filter(|m| m.panel == 0 && pr.sells_easily(&m.name, m.value_ex)).map(|m| m.value_ex).sum();
        let unit = self.cfg.display_unit.clone();
        let fmt = |ex: f64| pr.format_ex(ex, &unit);
        let floor = if sum.lower_bound() { "\u{2265} " } else { "" };
        let mut lines: Vec<(String, Color, f32, bool)> = vec![
            ("If you sell this whole tab".into(), GOLD, 15.0, true),
            (format!("{floor}{div}   \u{00b7}   {floor}{chaos}"), WHITE, 22.0, true),
        ];
        if sum.total_ex > 0.0 {
            let pct = 100.0 * easy / sum.total_ex;
            let slow = sum.total_ex - easy;
            lines.push(if pct >= 99.5 { ("everything in it trades a lot: easy to sell".into(), UP, 13.0, false) } else {
                (format!("{pct:.0}% sells easily \u{00b7} {} in items that trade little", fmt(slow)), if pct < 60.0 { WARN } else { DIM }, 13.0, false)
            });
        }
        if sum.max_ex > sum.total_ex * 1.05 && sum.total_ex > 0.0 {
            lines.push((format!("up to {} if look-alike items are the pricier ones", fmt(sum.max_ex)), DIM, 12.0, false));
        }
        lines.push((format!("{} items priced \u{00b7} {} cells not priced", sum.priced, sum.unpriced), DIM, 13.0, false));
        if sum.unidentified > 0 {
            lines.push((format!("{} stacks not identified (not counted)", sum.unidentified), WARN, 13.0, false));
        }
        if sum.unreadable > 0 {
            lines.push((format!("{} stack sizes unreadable (counted as 1)", sum.unreadable), WARN, 13.0, false));
        }
        for (name, qty, v) in &sum.top {
            let q = if *qty > 1 { format!("{qty}\u{00d7} ") } else { String::new() };
            lines.push((format!("  {q}{name}  {}", fmt(*v)), if *v >= self.cfg.highlight_ex { GOLD } else { DIM }, 13.0, false));
        }
        {
            let w = self.sh.wealth.lock();
            let t = w.totals();
            if t.tabs > 0 {
                lines.push((String::new(), DIM, 6.0, false));
                lines.push((format!("{} tab{} seen \u{00b7} {}  \u{00b7}  inventory {}", t.tabs, if t.tabs == 1 { "" } else { "s" }, fmt(t.stash_ex), fmt(t.inventory_ex)), DIM, 13.0, false));
                if t.change_ex.abs() >= 0.5 {
                    let up = t.change_ex > 0.0;
                    lines.push((format!("{} {} since your last visit", if up { "\u{25b2}" } else { "\u{25bc}" }, fmt(t.change_ex.abs())), if up { UP } else { DOWN }, 13.0, false));
                }
            }
        }
        let mut w = 0.0f32;
        let mut h = 12.0f32;
        for (t, _, sz, b) in &lines {
            w = w.max(self.fonts.measure(t, *sz, *b));
            h += self.fonts.line(*sz, *b).1 + 1.0;
        }
        let [stash, _] = crate::stash::layout(self.cv.w as i32, self.cv.h as i32);
        let s = stash.cell / 70.0;
        let r = Rect::new(stash.x + stash.cols as f32 * stash.cell + 24.0 * s, stash.y, w + 20.0, h);
        self.cv.fill_rrect(r, 6.0, Color::rgba(10, 10, 14, 228));
        self.cv.stroke_rrect(r, 6.0, 1.0, GOLD.with_alpha(120));
        let mut y = r.y + 6.0;
        for (t, c, sz, b) in lines {
            self.cv.text(self.fonts, r.x + 10.0, y, &t, sz, b, c);
            y += self.fonts.line(sz, b).1 + 1.0;
        }
    }

    fn toast(&mut self) {
        let Some((text, at)) = self.sh.hud.lock().toast.clone() else { return };
        let age = unix_now() - at;
        if age > 2.0 {
            return;
        }
        let a = if age < 1.5 { 1.0 } else { (1.0 - (age - 1.5) / 0.5).max(0.0) } as f32;
        let w = self.width(&text, 21.0, true) + 48.0;
        let h = self.line_h(21.0, true) + 20.0;
        let r = Rect::new((self.cv.w as f32 - w) / 2.0, self.cv.h as f32 * 0.14, w, h);
        self.cv.fill_rrect(r, 10.0, Color::rgba(12, 10, 8, 225).scale_alpha(a));
        self.cv.stroke_rrect(r, 10.0, 1.5, Color::rgba(242, 184, 75, 200).scale_alpha(a));
        self.cv.text(self.fonts, r.x + 24.0, r.y + 10.0, &text, 21.0, true, Color::rgb(255, 255, 255).scale_alpha(a));
    }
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

/// Draw every badge / card variant onto a PNG (design check without the game).
/// Draw the stash borders and value panel exactly as the overlay would, over a captured frame.
pub fn render_stash_preview(sh: &Shared, bgra: &[u8], w: i32, h: i32, scan: &crate::stash::FrameScan, out: &std::path::Path) {
    let mut fonts = Fonts::load();
    let mut icons: HashMap<String, Option<Icon>> = HashMap::new();
    let cfg = sh.cfg.read().clone();
    let rates = sh.prices.rates();
    let mut px = vec![0u32; (w * h) as usize];
    let mut p = Painter { cv: Canvas { w, h, px: &mut px }, fonts: &mut fonts, icons: &mut icons, sh, cfg: &cfg, rates };
    p.stash_borders(&scan.marks, cfg.highlight_ex.max(cfg.min_show_ex(&rates)));
    if let Some(sum) = &scan.panels[0] {
        p.wealth_panel(sum, &scan.marks);
    }
    drop(p);
    let mut raw = Vec::with_capacity((w * h * 4) as usize);
    for (i, &q) in px.iter().enumerate() {
        let a = q >> 24;
        let ch = |c: u32, g: u8| (c + g as u32 * (255 - a) / 255).min(255) as u8;
        raw.extend_from_slice(&[ch((q >> 16) & 255, bgra[i * 4 + 2]), ch((q >> 8) & 255, bgra[i * 4 + 1]), ch(q & 255, bgra[i * 4]), 255]);
    }
    if let Some(img) = image::RgbaImage::from_raw(w as u32, h as u32, raw) {
        let _ = img.save(out);
    }
}

pub fn render_samples(sh: &Shared, out: &std::path::Path) {
    use crate::style::Style;
    use crate::trade::LookupCard;
    use crate::valuation::value_label;
    let (w, h) = (1180i32, 760i32);
    let mut fonts = Fonts::load();
    let mut icons: HashMap<String, Option<Icon>> = HashMap::new();
    let cfg = sh.cfg.read().clone();
    let rates = sh.prices.rates();
    let mut px = vec![0u32; (w * h) as usize];
    let mut p = Painter { cv: Canvas { w, h, px: &mut px }, fonts: &mut fonts, icons: &mut icons, sh, cfg: &cfg, rates };
    // mock ground labels so the badges have something to sit beside
    let item = |id: u64, x: f64, y: f64, w: f64, pay: Option<Payload>, hover: bool| ShownItem { id, x, y, w, h: 28.0, hover, payload: pay.map(Arc::new) };
    let mut samples: Vec<(ShownItem, String)> = vec![];
    let mut add = |name: &str, qty: u32, style: Style, x: f64, y: f64, w: f64, hover: bool, id: u64| {
        if let Some(mut pay) = value_label(&sh.prices, name, qty, style) {
            pay.hover = hover;
            samples.push((item(id, x, y, w, Some(pay), hover), name.to_string()));
        }
    };
    add("Divine Orb", 1, Style::STier, 30.0, 30.0, 130.0, false, 1);
    add("Chaos Orb", 3, Style::Other, 330.0, 30.0, 160.0, false, 2);
    add("Orb of Annulment", 1, Style::Other, 640.0, 30.0, 220.0, false, 3);
    add("Exalted Orb", 1, Style::Other, 30.0, 110.0, 130.0, false, 4);
    add("Orb of Alchemy", 1, Style::Other, 330.0, 110.0, 160.0, false, 5);
    add("Vaal Orb", 4, Style::Other, 640.0, 110.0, 120.0, true, 6);
    add("Silk Robe", 1, Style::Unique, 30.0, 190.0, 130.0, false, 7);
    add("Temporalis", 1, Style::Unique, 330.0, 190.0, 160.0, false, 8);
    for (it, name) in &samples {
        // faux label box
        p.cv.fill_rrect(Rect::new(it.x as f32, it.y as f32, it.w as f32, it.h as f32), 2.0, Color::rgb(210, 178, 135));
        p.cv.text(p.fonts, it.x as f32 + 8.0, it.y as f32 + 3.0, name, 18.0, false, Color::rgb(0, 0, 0));
        p.badge(it, (it.x, it.y));
    }
    let mut card = |id: u64, x: f64, y: f64, c: LookupCard| {
        let mut pay = Payload::lookup(c);
        pay.hover = true;
        let it = item(id, x, y, 130.0, Some(pay.clone()), true);
        p.cv.fill_rrect(Rect::new(x as f32 - 20.0, y as f32 - 8.0, 260.0, 120.0), 3.0, Color::rgba(8, 8, 8, 240));
        p.cv.stroke_rrect(Rect::new(x as f32 - 20.0, y as f32 - 8.0, 260.0, 120.0), 3.0, 2.0, Color::rgb(120, 100, 70));
        p.cv.text(p.fonts, x as f32 + 20.0, y as f32, "Heavy Belt", 20.0, true, Color::rgb(200, 200, 200));
        p.lookup_card(&it, (x, y), &pay);
    };
    let base = LookupCard { title: "Heavy Belt · ilvl 81".into(), smart: None, usual_ex: None, state: LookupState::Ready, low_ex: 1.0, avg_ex: 1.0, high_ex: 1.0, total: 3377, sampled: 10,
                            caution: vec!["crowded (3377 listings): asking prices race to the bottom".into()], extra_l: 90.0, extra_r: 90.0, due: 0.0 };
    card(10, 60.0, 290.0, base.clone());
    card(11, 400.0, 290.0, LookupCard { title: "Heavy Belt · ilvl 82 · magic, 2 mods".into(), low_ex: 12.0, avg_ex: 61.5, high_ex: 240.0, total: 38, sampled: 10,
         caution: vec!["wide spread: the average is skewed".into()], ..base.clone() });
    card(12, 760.0, 290.0, LookupCard { title: "Stellar Amulet · ilvl 80 · magic, 1 mod".into(), low_ex: 450.0, avg_ex: 520.0, high_ex: 600.0, total: 2, sampled: 2,
         caution: vec!["thin market (2 listings): price unreliable".into()], ..base.clone() });
    card(13, 60.0, 450.0, LookupCard { title: "Heavy Belt · ilvl 81".into(), state: LookupState::Pending, due: unix_now() + 14.4, usual_ex: Some(1.0), ..Default::default() });
    card(14, 400.0, 450.0, LookupCard { title: "Gold Ring · ilvl 79".into(), state: LookupState::Failed("the trade site wants a break: ready in 9 min".into()), ..Default::default() });
    card(15, 760.0, 450.0, LookupCard { title: "Lapis Amulet · ilvl 70".into(), state: LookupState::NoListings, ..Default::default() });
    card(19, 1160.0, 290.0, LookupCard { title: "Gloomform · rolls 44%".into(), state: LookupState::Usual, usual_ex: Some(1.0), ..Default::default() });
    let smart = |confidence, matched, at_least| Some(crate::smart::Estimate { confidence, matched, of: 5, sellers: 9, at_least,
        keys: ["30% increased Movement Speed", "life 139", "elemental resistance 83", "chaos resistance 17", "armour 1200"].map(String::from).to_vec() });
    card(16, 60.0, 600.0, LookupCard { title: "Monument Greaves · ilvl 78 · rare".into(), low_ex: 240.0, avg_ex: 420.0, high_ex: 900.0, total: 23, smart: smart(Confidence::High, 5, false), caution: vec![], ..base.clone() });
    card(17, 560.0, 600.0, LookupCard { title: "Monument Greaves · ilvl 82 · rare".into(), low_ex: 12.0, avg_ex: 61.5, high_ex: 240.0, total: 38, smart: smart(Confidence::Low, 3, true), caution: vec![], ..base.clone() });
    card(18, 980.0, 600.0, LookupCard { title: "Foxshade · corrupted · rolls 84%".into(), low_ex: 1494.0, avg_ex: 2690.0, high_ex: 2989.0, total: 8, usual_ex: Some(1.0),
        caution: vec![], smart: Some(crate::smart::Estimate { confidence: Confidence::Low, matched: 2, of: 4,
        keys: ["corrupted", "4 sockets", "+30 to Dexterity (100%)", "+107 to Evasion Rating (68%)"].map(String::from).to_vec(), sellers: 8, at_least: true }), ..base.clone() });
    drop(p);
    let mut raw = Vec::with_capacity((w * h * 4) as usize);
    for &q in px.iter() {
        let a = q >> 24;
        // composite over a dark 'ground' for viewing
        let ground = [30u32, 26, 22];
        let ch = |c: u32, g: u32| (c + g * (255 - a) / 255).min(255) as u8;
        raw.extend_from_slice(&[ch((q >> 16) & 255, ground[0]), ch((q >> 8) & 255, ground[1]), ch(q & 255, ground[2]), 255]);
    }
    if let Some(img) = image::RgbaImage::from_raw(w as u32, h as u32, raw) {
        let _ = img.save(out);
    }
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
        let rates = sh.prices.rates();
        let fr = sh.frame.lock().clone();
        smoother.latency = cfg.lead_ms / 1000.0;
        let inputs: Vec<SmoothInput> = fr.items.iter().map(|i| SmoothInput { id: i.id, x: i.x, y: i.y, hover: i.hover }).collect();
        let disp = smoother.update(now_s(), fr.t, fr.vx, fr.vy, &inputs);
        let min_ex = cfg.min_show_ex(&rates);

        let (w, h) = (s.w, s.h);
        let mut p = Painter { cv: Canvas { w, h, px: s.pixels() }, fonts: &mut fonts, icons: &mut icons, sh: &sh, cfg: &cfg, rates };
        p.cv.clear();
        // value borders in the stash / inventory (panels don't move, so no follower needed)
        let (marks, stash_open, stash_sum) = {
            let m = sh.marks.lock();
            if m.at.is_some_and(|t| t.elapsed() < Duration::from_millis(1500)) { (m.items.clone(), m.open[0], m.panels[0].clone()) } else { (vec![], false, None) }
        };
        p.stash_borders(&marks, cfg.highlight_ex.max(min_ex));
        let stale = now_s() - fr.t > 0.4; // the follower stopped producing frames: don't show frozen badges
        for it in fr.items.iter().filter(|_| !stale) {
            let Some(pay) = it.payload.as_deref() else { continue };
            let lookup = pay.kind == PayKind::Lookup;
            if pay.kind == PayKind::Gold || (pay.value_ex.is_none() && !lookup) {
                continue;
            }
            if !lookup && pay.max_ex < min_ex {
                continue;
            }
            let wanted = if it.hover { cfg.show_hover_badges } else { cfg.show_ground_badges };
            if !wanted && !lookup {
                continue;
            }
            let pos = disp.get(&it.id).copied().unwrap_or((it.x, it.y));
            p.badge(it, pos);
        }
        if let Some(sum) = stash_sum.as_ref().filter(|_| stash_open) {
            p.wealth_panel(sum, &marks); // instead of the HUD, which sits where the stash grid is
        } else if !stash_open {
            p.hud();
        }
        p.toast();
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
