//! Fast label follower: keeps price badges glued to their labels.
//!
//! OCR finds labels slowly (~130 ms per frame). The follower then re-finds each
//! label on every game frame by template matching (half resolution,
//! sub-pixel). Ground labels are fixed in the world, so when the player moves
//! they all shift by the same camera motion: each frame we estimate that one
//! shared displacement (median over locked-on labels) and move every ground
//! badge by it, nudging towards each label's own measurement. Per-label
//! matching noise therefore never shakes the badges.

use std::sync::Arc;

use crate::ncc::{Gray, Template, search_tight, search_wide};
use crate::smooth::VelocityEstimator;
use crate::valuation::Payload;

const MATCH_MIN: f32 = 0.62; // NCC score to accept a match
const PULL: f64 = 0.3; // how strongly a ground badge is pulled to its own measurement per frame
const SNAP_PX: f64 = 14.0; // own measurement this far from the consensus -> trust it instead

/// Half-resolution template around a label, plus where its top-left sits relative to the label box.
#[derive(Debug)]
pub struct TrackTpl {
    pub tpl: Template,
    pub off_x: f64, // template top-left (full-res) = label x + off_x
    pub off_y: f64,
}

/// Cut a template out of the half-resolution frame around a label box.
pub fn make_template(gray_half: &Gray, x: f64, y: f64, w: f64, h: f64) -> Option<Arc<TrackTpl>> {
    let pad = 0.35 * h;
    let (x0, y0) = (((x - pad) * 0.5) as i64, ((y - pad * 0.6) * 0.5) as i64);
    let (x1, y1) = (((x + w + pad) * 0.5) as i64, ((y + h + pad * 0.6) * 0.5) as i64);
    if x0 < 0 || y0 < 0 || x1 > gray_half.w as i64 || y1 > gray_half.h as i64 || x1 - x0 < 8 || y1 - y0 < 6 {
        return None; // keep the padding geometry exact: skip edge labels
    }
    let img = gray_half.crop(x0 as usize, y0 as usize, x1 as usize, y1 as usize);
    if img.std_dev() <= 4.0 {
        return None; // flat patch can't be tracked
    }
    Some(Arc::new(TrackTpl { tpl: Template::new(img), off_x: (2 * x0) as f64 - x, off_y: (2 * y0) as f64 - y }))
}

#[derive(Clone)]
pub struct FollowItem {
    pub id: u64,
    pub x: f64, // label box, client pixels (full resolution)
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub tpl: Option<Arc<TrackTpl>>,
    pub payload: Option<Arc<Payload>>,
    pub misses: u32,
    pub visible: bool,
    pub fresh: bool, // just added: search a wider area once
    pub hover: bool, // tooltips move with the cursor, not the camera
    pub score: f32,
}

impl FollowItem {
    pub fn new(id: u64, x: f64, y: f64, w: f64, h: f64, tpl: Option<Arc<TrackTpl>>, payload: Option<Arc<Payload>>, hover: bool) -> Self {
        Self { id, x, y, w, h, tpl, payload, misses: 0, visible: true, fresh: true, hover, score: 0.0 }
    }
}

/// What the overlay paints.
#[derive(Clone, Default)]
pub struct ShownItem {
    pub id: u64,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub hover: bool,
    pub payload: Option<Arc<Payload>>,
}

#[derive(Clone, Default)]
pub struct FollowFrame {
    pub items: Vec<ShownItem>,
    pub t: f64,  // time of the screen content these positions were measured on
    pub vx: f64, // camera velocity, px/s
    pub vy: f64,
}

/// Pixel source in client coordinates. Returns the data and the actual (clamped) rect read.
pub trait Source {
    fn read(&mut self, x: i32, y: i32, w: i32, h: i32) -> Option<(Vec<u8>, i32, i32, i32, i32)>;
}

pub struct FollowerCore {
    pub items: Vec<FollowItem>,
    est: VelocityEstimator,
    pub vx: f64,
    pub vy: f64,
    last_frame_t: f64,
}

impl FollowerCore {
    pub fn new() -> Self {
        Self { items: vec![], est: VelocityEstimator::default(), vx: 0.0, vy: 0.0, last_frame_t: 0.0 }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.est.reset();
        self.vx = 0.0;
        self.vy = 0.0;
    }

    /// Merge a fresh OCR result. Items already tracked keep their (fresher) position.
    pub fn sync(&mut self, incoming: Vec<FollowItem>) {
        let mut next: Vec<FollowItem> = Vec::with_capacity(incoming.len());
        for it in incoming {
            if let Some(old) = self.items.iter().find(|o| o.id == it.id) {
                let mut o = old.clone();
                o.payload = it.payload.clone();
                o.hover = it.hover;
                if it.tpl.is_some() && it.misses == 0 {
                    // Swapping the template of a label we're locked onto would nudge the badge
                    // (each OCR crop is offset by a pixel or two): only take it when tracking is weak.
                    if !o.visible {
                        o.tpl = it.tpl.clone();
                        (o.x, o.y, o.w, o.h) = (it.x, it.y, it.w, it.h);
                        o.fresh = true;
                    } else if o.score < 0.75 {
                        o.tpl = it.tpl.clone();
                        o.w = it.w;
                        o.h = it.h;
                    }
                }
                next.push(o);
            } else if it.tpl.is_some() && it.misses == 0 {
                next.push(it);
            }
        }
        self.items = next;
    }

    /// Process one screen update. `new_frame` is false when nothing was presented
    /// (the camera did not move in that time). `client` is the game's client size.
    pub fn tick(&mut self, src: &mut dyn Source, client: (i32, i32), frame_t: f64, new_frame: bool) -> FollowFrame {
        if self.items.is_empty() {
            self.est.reset();
            (self.vx, self.vy) = (0.0, 0.0);
            self.last_frame_t = frame_t;
            return FollowFrame { items: vec![], t: frame_t, vx: 0.0, vy: 0.0 };
        }
        if !new_frame {
            (self.vx, self.vy) = self.est.add(frame_t, 0.0, 0.0);
            return self.frame(self.last_frame_t);
        }
        let dt = (frame_t - self.last_frame_t).clamp(1e-3, 0.25);
        self.last_frame_t = frame_t;
        let (pvx, pvy) = (self.vx * dt, self.vy * dt);
        let speed = self.vx.hypot(self.vy);

        // Search windows (client px), per item: template top-left range + template extent.
        struct Win { cx: f64, cy: f64, rx: f64, ry: f64, wide: bool }
        let mut wins: Vec<Option<Win>> = Vec::with_capacity(self.items.len());
        let (mut ux0, mut uy0, mut ux1, mut uy1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for it in &self.items {
            let Some(t) = &it.tpl else { wins.push(None); continue };
            let wide = it.fresh || !it.visible || it.score < 0.5;
            let (px, py) = if it.hover || wide { (0.0, 0.0) } else { (pvx, pvy) };
            let (cx, cy) = (it.x + t.off_x + px, it.y + t.off_y + py);
            let (rx, ry) = if wide {
                let m = (3.0 * (it.h * 2.0).max(40.0)).max(0.45 * speed + 60.0);
                (m, 0.7 * m)
            } else {
                let r = 10.0 + 0.02 * speed;
                (r, r)
            };
            let (tw, th) = (2.0 * t.tpl.half.w as f64, 2.0 * t.tpl.half.h as f64);
            ux0 = ux0.min(cx - rx);
            uy0 = uy0.min(cy - ry);
            ux1 = ux1.max(cx + rx + tw);
            uy1 = uy1.max(cy + ry + th);
            wins.push(Some(Win { cx, cy, rx, ry, wide }));
        }
        if ux0 > ux1 {
            return self.frame(frame_t);
        }
        // even-aligned union region inside the client area
        let gx0 = ((ux0.max(0.0)) as i32) & !1;
        let gy0 = ((uy0.max(0.0)) as i32) & !1;
        let gx1 = (ux1.min(client.0 as f64)) as i32;
        let gy1 = (uy1.min(client.1 as f64)) as i32;
        let Some((data, rx0, ry0, rw, rh)) = src.read(gx0, gy0, gx1 - gx0, gy1 - gy0) else {
            return self.frame(frame_t);
        };
        let gray = Gray::half_from_bgra(&data, rw as usize, rh as usize);

        // Per-item measurement of the label box top-left (client px).
        let mut meas: Vec<Option<(f64, f64)>> = vec![None; self.items.len()];
        for (i, (it, w)) in self.items.iter_mut().zip(wins.iter()).enumerate() {
            let (Some(t), Some(w)) = (&it.tpl, w) else { continue };
            let (lx, ly) = ((w.cx - rx0 as f64) / 2.0, (w.cy - ry0 as f64) / 2.0); // template top-left, half-res, region coords
            let m = if w.wide {
                search_wide(&gray, &t.tpl, (lx - w.rx / 2.0) as i64, (ly - w.ry / 2.0) as i64, (lx + w.rx / 2.0) as i64, (ly + w.ry / 2.0) as i64)
            } else {
                search_tight(&gray, &t.tpl, lx, ly, (w.rx / 2.0).ceil() as i64)
            };
            if let Some(m) = m {
                it.score = m.score;
                if m.score >= MATCH_MIN {
                    meas[i] = Some((rx0 as f64 + 2.0 * m.x - t.off_x, ry0 as f64 + 2.0 * m.y - t.off_y));
                }
            } else {
                it.score = 0.0;
            }
        }

        // Shared camera displacement from ground labels that were already locked on.
        let mut d: Vec<(f64, f64)> = Vec::new();
        for (it, m) in self.items.iter().zip(meas.iter()) {
            if let Some(m) = m {
                if !it.hover && it.visible && !it.fresh {
                    d.push((m.0 - it.x, m.1 - it.y));
                }
            }
        }
        let (dx, dy) = if d.is_empty() {
            (pvx, pvy)
        } else {
            let med = |mut v: Vec<f64>| { v.sort_by(|a, b| a.partial_cmp(b).unwrap()); v[v.len() / 2] };
            (med(d.iter().map(|p| p.0).collect()), med(d.iter().map(|p| p.1).collect()))
        };
        (self.vx, self.vy) = self.est.add(frame_t, dx, dy);

        for (it, m) in self.items.iter_mut().zip(meas.iter()) {
            match (it.hover, m) {
                (true, Some(m)) => (it.x, it.y) = *m,
                (true, None) => {}
                (false, None) => {
                    it.x += dx;
                    it.y += dy;
                }
                (false, Some(m)) => {
                    let (ex, ey) = (it.x + dx, it.y + dy); // consensus prediction
                    let (rx, ry) = (m.0 - ex, m.1 - ey);
                    if it.fresh || rx.abs() > SNAP_PX || ry.abs() > SNAP_PX {
                        (it.x, it.y) = *m;
                    } else {
                        (it.x, it.y) = (ex + PULL * rx, ey + PULL * ry);
                    }
                }
            }
            if m.is_some() {
                (it.misses, it.visible, it.fresh) = (0, true, false);
            } else {
                it.misses += 1;
                if it.misses >= 3 {
                    it.visible = false;
                }
            }
        }
        self.frame(frame_t)
    }

    fn frame(&self, t: f64) -> FollowFrame {
        FollowFrame {
            items: self.items.iter().filter(|i| i.visible).map(|i| ShownItem {
                id: i.id, x: i.x, y: i.y, w: i.w, h: i.h, hover: i.hover, payload: i.payload.clone(),
            }).collect(),
            t, vx: self.vx, vy: self.vy,
        }
    }
}

impl Default for FollowerCore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Smooth textured world, rendered as BGRA, with "labels" = distinct bright patches.
    struct PanSource {
        world: Vec<u8>,
        ww: usize,
        wh: usize,
        cx: f64,
        cy: f64,
    }

    fn lum(fx: f64, fy: f64) -> u8 {
        let v = 110.0 + 35.0 * (fx * 0.31).sin() * (fy * 0.23).cos() + 30.0 * (fx * 0.11 + fy * 0.17).sin() + 20.0 * ((fx * 0.07).cos() * (fy * 0.13).sin());
        v.clamp(0.0, 255.0) as u8
    }

    /// World with label patches at the given centres (a textured rectangle on a darker ground).
    fn world(ww: usize, wh: usize, labels: &[(f64, f64)]) -> Vec<u8> {
        let mut buf = vec![255u8; ww * wh * 4];
        for y in 0..wh {
            for x in 0..ww {
                let mut v = lum(x as f64, y as f64) / 2;
                for (lx, ly) in labels {
                    if (x as f64 - lx).abs() < 70.0 && (y as f64 - ly).abs() < 14.0 {
                        v = 150 + (lum(x as f64 * 2.3, y as f64 * 3.1) / 3);
                    }
                }
                let p = (y * ww + x) * 4;
                buf[p] = v;
                buf[p + 1] = v;
                buf[p + 2] = v;
            }
        }
        buf
    }

    impl Source for PanSource {
        fn read(&mut self, x: i32, y: i32, w: i32, h: i32) -> Option<(Vec<u8>, i32, i32, i32, i32)> {
            let (x0, y0) = (x.max(0), y.max(0));
            let (x1, y1) = ((x + w).min(2560), (y + h).min(1440));
            let (ox, oy) = (self.cx.round() as i32, self.cy.round() as i32);
            let mut out = Vec::with_capacity(((x1 - x0) * (y1 - y0) * 4) as usize);
            for yy in y0..y1 {
                let row = ((yy + oy) as usize * self.ww + (x0 + ox) as usize) * 4;
                out.extend_from_slice(&self.world[row..row + (x1 - x0) as usize * 4]);
            }
            Some((out, x0, y0, x1 - x0, y1 - y0))
        }
    }

    const LABELS: [(f64, f64); 4] = [(1500.0, 700.0), (1000.0, 800.0), (1800.0, 1000.0), (1200.0, 600.0)];

    fn setup() -> (PanSource, FollowerCore) {
        let (ww, wh) = (3000usize, 1900usize);
        let mut src = PanSource { world: world(ww, wh, &LABELS), ww, wh, cx: 200.0, cy: 200.0 };
        let (frame, ..) = src.read(0, 0, 2560, 1440).unwrap();
        let gray = Gray::half_from_bgra(&frame, 2560, 1440);
        let mut core = FollowerCore::new();
        let items = LABELS.iter().enumerate().map(|(i, (wx, wy))| {
            let (x, y) = (wx - 200.0 - 70.0, wy - 200.0 - 14.0);
            FollowItem::new(i as u64, x, y, 140.0, 28.0, make_template(&gray, x, y, 140.0, 28.0), None, false)
        }).collect();
        core.sync(items);
        let _ = src.wh;
        (src, core)
    }

    #[test]
    fn badges_follow_pan_without_jitter() {
        let (mut src, mut core) = setup();
        let mut errs: Vec<(f64, f64)> = vec![];
        let mut t = 0.0;
        for step in 0..60 {
            src.cx += 9.0;
            src.cy -= 4.0;
            t += 1.0 / 60.0;
            let fr = core.tick(&mut src, (2560, 1440), t, true);
            assert_eq!(fr.items.len(), LABELS.len(), "step {step}");
            if step >= 25 {
                for it in &fr.items {
                    let (wx, wy) = LABELS[it.id as usize];
                    errs.push((it.x - (wx - 70.0 - src.cx.round()), it.y - (wy - 14.0 - src.cy.round())));
                }
            }
        }
        let max = errs.iter().fold(0.0f64, |m, e| m.max(e.0.abs()).max(e.1.abs()));
        let mean_x = errs.iter().map(|e| e.0).sum::<f64>() / errs.len() as f64;
        let sd_x = (errs.iter().map(|e| (e.0 - mean_x).powi(2)).sum::<f64>() / errs.len() as f64).sqrt();
        println!("max err {max:.2} px, jitter sd {sd_x:.2} px");
        assert!(max < 2.5, "max err {max}");
        assert!(sd_x < 1.0, "jitter {sd_x}");
    }

    #[test]
    fn badge_hides_when_label_disappears() {
        let (mut src, mut core) = setup();
        core.items.truncate(1);
        core.tick(&mut src, (2560, 1440), 0.016, true);
        assert_eq!(core.frame(0.016).items.len(), 1);
        src.world = world(3000, 1900, &[]); // picked up
        for k in 0..4 {
            core.tick(&mut src, (2560, 1440), 0.032 + k as f64 * 0.016, true);
        }
        assert!(core.frame(0.1).items.is_empty());
    }

    #[test]
    fn repeated_screen_frames_do_not_stall_velocity() {
        // The game hasn't presented a new frame between two of our updates: that must not read as 'camera stopped'.
        let (mut src, mut core) = setup();
        let mut t = 0.0;
        let mut vs = vec![];
        for _ in 0..40 {
            src.cx += 6.0;
            t += 1.0 / 60.0;
            core.tick(&mut src, (2560, 1440), t, true);
            vs.push(core.vx);
        }
        // camera moves +6px/frame => labels move left at ~ -360 px/s
        assert!(vs[30..].iter().all(|v| *v < -250.0), "{:?}", &vs[30..]);
    }
}
