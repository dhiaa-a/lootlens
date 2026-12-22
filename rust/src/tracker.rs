//! Follow ground labels across OCR frames and turn them into drop events.
//!
//! A label seen for the first time is a candidate; once it shows up in
//! `confirm_hits` frames it counts as one drop. Tracks survive short
//! occlusions. When the camera moves every label shifts by the same vector,
//! which we estimate by consensus and use to match shifted positions. Counted
//! drops that leave the screen are remembered in world coordinates (dead
//! reckoning), so a label that scrolls back into view is not counted twice.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::matcher::{Detection, Kind};
use crate::follower::TrackTpl;
use crate::util::unix_now;
use crate::valuation::Payload;

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Track {
    pub id: u64,
    pub name: String,
    pub qty: u32,
    pub kind: Kind,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub first_seen: f64,
    pub last_seen: f64,
    pub hits: u32,
    pub counted: bool,
    pub counted_qty: u32,
    bigger: (u32, u32), // a stack size above the counted one, and how often it was read
    pub hover_votes: i32, // recent frames that read this label as a tooltip (sticky classification)
    pub value_ex: Option<f64>,
    pub payload: Option<Payload>,
    pub tpl: Option<Arc<TrackTpl>>,
}

impl Track {
    pub fn cx(&self) -> f64 {
        self.x + self.w / 2.0
    }
    pub fn cy(&self) -> f64 {
        self.y + self.h / 2.0
    }
}

/// How long a label that vanished in the middle of the screen may come back as the same drop.
const COVERED_S: f64 = 30.0;

#[derive(Default, Debug)]
pub struct UpdateResult {
    pub confirmed: Vec<u64>,         // tracks that just reached the confirmation threshold
    pub grown: Vec<(u64, u32)>,      // counted tracks whose stack turned out bigger, and by how much
    pub assigned: Vec<Option<u64>>,  // detection index -> track id (None if it was a duplicate reading)
}

/// A counted label that is no longer on screen.
struct Ghost {
    name: String,
    qty: u32,
    x: f64, // world position
    y: f64,
    seen: f64,
    left: bool, // it scrolled off the edge; otherwise it was picked up or covered
}

pub struct DropTracker {
    pub confirm_hits: u32,
    pub ttl_s: f64,
    pub ghost_s: f64,
    max_jump: f64,
    max_shift: f64,
    pub tracks: Vec<Track>,
    ghosts: Vec<Ghost>,
    frame_h: f64,
    pub cam_x: f64,
    pub cam_y: f64,
    next_id: u64,
}

impl DropTracker {
    pub fn new(frame_h: f64) -> Self {
        let mut t = Self { confirm_hits: 2, ttl_s: 2.0, ghost_s: 600.0, max_jump: 0.0, max_shift: 0.0, tracks: vec![],
                           ghosts: vec![], cam_x: 0.0, cam_y: 0.0, next_id: 1, frame_h };
        t.set_frame_height(frame_h);
        t
    }

    pub fn set_frame_height(&mut self, h: f64) {
        self.frame_h = h;
        self.max_jump = 0.12 * h; // max label movement between frames (after shift)
        self.max_shift = 0.35 * h; // max camera movement between frames
    }

    pub fn reset(&mut self) {
        self.tracks.clear();
        self.ghosts.clear();
        self.cam_x = 0.0;
        self.cam_y = 0.0;
    }

    /// New area: nothing on screen can be a previously counted label.
    pub fn zone_changed(&mut self) {
        self.reset();
    }

    /// Camera motion between frames, by consensus: every (detection, track) pair
    /// with the same name is a candidate displacement; the one most pairs agree
    /// on wins, so wrong pairings (identical items, OCR flicker) are outvoted.
    fn estimate_shift(&self, dets: &[Detection]) -> (f64, f64) {
        let mut cands: Vec<(f64, f64)> = Vec::new();
        for d in dets {
            for t in &self.tracks {
                if t.name == d.name && t.kind != Kind::Hover && d.kind != Kind::Hover {
                    let (dx, dy) = (d.line.cx() as f64 - t.cx(), d.line.cy() as f64 - t.cy());
                    if dx.hypot(dy) <= self.max_shift {
                        cands.push((dx, dy));
                    }
                }
            }
        }
        if cands.is_empty() {
            return (0.0, 0.0);
        }
        let tol = 12.0f64.max(0.25 * self.max_jump);
        let mut best: Vec<(f64, f64)> = Vec::new();
        for &(cx, cy) in &cands {
            let inl: Vec<(f64, f64)> = cands.iter().copied().filter(|&(x, y)| (x - cx).abs() <= tol && (y - cy).abs() <= tol).collect();
            let better = inl.len() > best.len()
                || (inl.len() == best.len() && !best.is_empty() && cx.hypot(cy) < best[0].0.hypot(best[0].1));
            if better {
                best = inl;
            }
        }
        let n = best.len() as f64;
        (best.iter().map(|c| c.0).sum::<f64>() / n, best.iter().map(|c| c.1).sum::<f64>() / n)
    }

    pub fn update(&mut self, dets: &[Detection], now: f64) -> UpdateResult {
        let (sx, sy) = self.estimate_shift(dets);
        self.cam_x += sx;
        self.cam_y += sy;
        let mut unmatched: BTreeSet<usize> = (0..self.tracks.len()).collect();
        let mut res = UpdateResult { confirmed: vec![], grown: vec![], assigned: vec![None; dets.len()] };
        let mut order: Vec<usize> = (0..dets.len()).collect();
        order.sort_by(|&a, &b| dets[b].score.partial_cmp(&dets[a].score).unwrap());

        for di in order {
            let d = &dets[di];
            let (dcx, dcy) = (d.line.cx() as f64, d.line.cy() as f64);
            let mut best: Option<(usize, f64)> = None;
            for &i in &unmatched {
                let t = &self.tracks[i];
                if t.name != d.name {
                    continue;
                }
                let shifted = (dcx - (t.cx() + sx)).hypot(dcy - (t.cy() + sy));
                let unshifted = (dcx - t.cx()).hypot(dcy - t.cy()) * 1.25; // fallback when the shift guess is off
                let dist = shifted.min(unshifted);
                if dist <= self.max_jump && best.is_none_or(|b| dist < b.1) {
                    best = Some((i, dist));
                }
            }
            let idx;
            if let Some((i, _)) = best {
                unmatched.remove(&i);
                let t = &mut self.tracks[i];
                t.x = d.line.x as f64;
                t.y = d.line.y as f64;
                t.w = d.line.w as f64;
                t.h = d.line.h as f64;
                t.last_seen = now;
                t.hits += 1;
                t.qty = t.qty.max(d.qty);
                // Stack counts only exist on tooltips, so once seen they stick; the
                // kind itself needs 2 of the last frames agreeing before it flips.
                t.hover_votes = if d.kind == Kind::Hover { (t.hover_votes + 1).min(4) } else { (t.hover_votes - 1).max(0) };
                t.kind = if t.hover_votes >= 2 { Kind::Hover } else { Kind::Ground };
                if d.kind == Kind::Hover && d.qty > 1 {
                    t.hover_votes = 4;
                }
                idx = i;
            } else if self.overlaps_existing(d) {
                continue; // duplicate reading of a label we already track (PoE never overlaps labels)
            } else {
                let mut t = Track {
                    id: self.next_id, name: d.name.clone(), qty: d.qty, kind: d.kind, x: d.line.x as f64, y: d.line.y as f64,
                    w: d.line.w as f64, h: d.line.h as f64, first_seen: now, last_seen: now, hits: 1, counted: false, counted_qty: 0, bigger: (0, 0),
                    hover_votes: if d.kind == Kind::Hover { 2 } else { 0 }, value_ex: None, payload: None, tpl: None,
                };
                self.next_id += 1;
                if let Some(n) = self.revive_ghost(&t) {
                    t.counted = true;
                    t.counted_qty = n;
                    t.qty = t.qty.max(n);
                    t.hits = self.confirm_hits;
                }
                self.tracks.push(t);
                idx = self.tracks.len() - 1;
            }
            let t = &mut self.tracks[idx];
            res.assigned[di] = Some(t.id);
            if !t.counted && t.kind == Kind::Ground && t.hits >= self.confirm_hits {
                t.counted = true;
                t.counted_qty = t.qty;
                res.confirmed.push(t.id);
            } else if t.counted && t.kind == Kind::Ground && d.kind == Kind::Ground && d.qty > t.counted_qty {
                // its "20x" was missed when it was counted; believe it when read twice
                t.bigger = if t.bigger.0 == d.qty { (d.qty, t.bigger.1 + 1) } else { (d.qty, 1) };
                if t.bigger.1 >= 2 {
                    res.grown.push((t.id, d.qty - t.counted_qty));
                    t.counted_qty = d.qty;
                }
            }
        }
        // Untouched tracks drift with the camera so they can be re-acquired.
        for &i in &unmatched {
            self.tracks[i].x += sx;
            self.tracks[i].y += sy;
        }
        let (cam_x, cam_y, ttl) = (self.cam_x, self.cam_y, self.ttl_s);
        let mut alive = Vec::with_capacity(self.tracks.len());
        for t in self.tracks.drain(..) {
            if now - t.last_seen <= ttl {
                alive.push(t);
            } else if t.counted {
                let (w, h) = (self.frame_h * 16.0 / 9.0, self.frame_h);
                let left = t.cx() < 0.12 * w || t.cx() > 0.88 * w || t.cy() < 0.12 * h || t.cy() > 0.8 * h;
                self.ghosts.push(Ghost { name: t.name.clone(), qty: t.counted_qty, x: t.cx() - cam_x, y: t.cy() - cam_y, seen: t.last_seen, left });
            }
        }
        self.tracks = alive;
        let gs = self.ghost_s;
        self.ghosts.retain(|g| now - g.seen <= if g.left { gs } else { COVERED_S });
        res
    }

    fn overlaps_existing(&self, d: &Detection) -> bool {
        self.tracks.iter().any(|t| {
            t.name == d.name
                && (d.line.cx() as f64 - t.cx()).abs() < 0.6 * t.w.max(d.line.w as f64)
                && (d.line.cy() as f64 - t.cy()).abs() < 1.2 * t.h.max(d.line.h as f64)
        })
    }

    /// A counted label that vanished (walked out of view) and came back.
    fn revive_ghost(&mut self, t: &Track) -> Option<u32> {
        let (wx, wy) = (t.cx() - self.cam_x, t.cy() - self.cam_y);
        let mut best: Option<(usize, f64)> = None;
        for (i, g) in self.ghosts.iter().enumerate() {
            // a bigger stack than the one remembered is another drop (a smaller one can be a lost "14x")
            if g.name != t.name || t.qty > g.qty {
                continue;
            }
            let d = (wx - g.x).hypot(wy - g.y);
            let reach = if g.left { 3.0 } else { 0.5 };
            if d <= reach * self.max_jump && best.is_none_or(|b| d < b.1) {
                best = Some((i, d));
            }
        }
        if let Some((i, _)) = best {
            return Some(self.ghosts.remove(i).qty);
        }
        None
    }

    pub fn track(&self, id: u64) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }
    pub fn track_mut(&mut self, id: u64) -> Option<&mut Track> {
        self.tracks.iter_mut().find(|t| t.id == id)
    }
}

// ------------------------------------------------------------------ session
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct DropEvent {
    pub name: String,
    pub qty: u32,
    pub value_ex: Option<f64>,
    pub at: f64,
}

#[derive(Clone, Debug)]
pub struct Session {
    pub started: f64,
    pub total_ex: f64,
    pub gold: u64,
    pub drops: u32,
    pub feed: Vec<DropEvent>,
}

impl Default for Session {
    fn default() -> Self {
        Self { started: unix_now(), total_ex: 0.0, gold: 0, drops: 0, feed: vec![] }
    }
}

impl Session {
    pub fn add(&mut self, ev: DropEvent) {
        if ev.name == "Gold" {
            self.gold += ev.qty as u64;
        } else {
            self.drops += 1;
            self.total_ex += ev.value_ex.unwrap_or(0.0);
        }
        self.feed.insert(0, ev);
        self.feed.truncate(40);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::OcrLine;
    use crate::style::Style;

    fn det(name: &str, x: i32, y: i32, qty: u32, kind: Kind) -> Detection {
        Detection { name: name.into(), qty, score: 100.0, line: OcrLine::new(name, x, y, 120, 26), kind, style: Style::Other }
    }
    fn g(name: &str, x: i32, y: i32) -> Detection {
        det(name, x, y, 1, Kind::Ground)
    }

    #[test]
    fn counts_once_and_follows_camera() {
        let mut tr = DropTracker::new(1440.0);
        assert!(tr.update(&[g("Divine Orb", 500, 500)], 0.0).confirmed.is_empty());
        assert_eq!(tr.update(&[g("Divine Orb", 510, 505)], 0.4).confirmed.len(), 1);
        tr.update(&[g("Divine Orb", 710, 505), g("Exalted Orb", 300, 300)], 0.8);
        let r = tr.update(&[g("Divine Orb", 910, 505), g("Exalted Orb", 500, 300)], 1.2);
        assert_eq!(r.confirmed.len(), 1);
        assert_eq!(tr.track(r.confirmed[0]).unwrap().name, "Exalted Orb");
    }

    #[test]
    fn single_frame_noise_is_not_a_drop() {
        let mut tr = DropTracker::new(1440.0);
        assert!(tr.update(&[g("Vaal Orb", 100, 100)], 0.0).confirmed.is_empty());
        assert!(tr.update(&[], 0.5).confirmed.is_empty());
        assert!(tr.update(&[], 3.0).confirmed.is_empty());
        assert!(tr.tracks.is_empty());
    }

    #[test]
    fn occlusion_and_return() {
        let mut tr = DropTracker::new(1440.0);
        tr.update(&[g("Divine Orb", 500, 500)], 0.0);
        assert_eq!(tr.update(&[g("Divine Orb", 500, 500)], 0.4).confirmed.len(), 1);
        tr.update(&[], 3.0);
        assert!(tr.update(&[g("Divine Orb", 505, 498)], 5.0).confirmed.is_empty());
        assert!(tr.update(&[g("Divine Orb", 505, 498)], 5.4).confirmed.is_empty());
    }

    #[test]
    fn the_next_drop_of_a_picked_up_item_counts() {
        // seen live: 1 then 2 exalts, 14 then 14 splinters, all picked up; the second ones were taken for the first
        let mut tr = DropTracker::new(1440.0);
        let drop = |tr: &mut DropTracker, x, q, t| {
            tr.update(&[det("Exalted Orb", x, 600, q, Kind::Ground)], t);
            tr.update(&[det("Exalted Orb", x, 600, q, Kind::Ground)], t + 0.3).confirmed.len()
        };
        assert_eq!(drop(&mut tr, 1200, 1, 0.0), 1);
        tr.update(&[], 5.0);
        assert_eq!(drop(&mut tr, 1200, 2, 6.0), 1); // bigger stack
        tr.update(&[], 12.0);
        assert_eq!(drop(&mut tr, 1500, 2, 13.0), 1); // elsewhere
        tr.update(&[], 20.0);
        tr.update(&[], 80.0);
        assert_eq!(drop(&mut tr, 1500, 2, 81.0), 1); // much later
    }

    #[test]
    fn two_identical_drops_are_two_events() {
        let mut tr = DropTracker::new(1440.0);
        let d = [g("Exalted Orb", 300, 300), g("Exalted Orb", 1200, 900)];
        tr.update(&d, 0.0);
        assert_eq!(tr.update(&d, 0.4).confirmed.len(), 2);
    }

    #[test]
    fn hover_never_counts_as_drop() {
        let mut tr = DropTracker::new(1440.0);
        tr.update(&[det("Divine Orb", 500, 500, 1, Kind::Hover)], 0.0);
        assert!(tr.update(&[det("Divine Orb", 500, 500, 1, Kind::Hover)], 0.4).confirmed.is_empty());
    }

    #[test]
    fn label_scrolls_off_screen_and_back_much_later() {
        let mut tr = DropTracker::new(1440.0);
        let anchor = |x| g("Regal Orb", x, 700);
        tr.update(&[g("Divine Orb", 1500, 500), anchor(800)], 0.0);
        assert_eq!(tr.update(&[g("Divine Orb", 1500, 500), anchor(800)], 0.4).confirmed.len(), 2);
        let (mut t, mut x_div, mut x_anchor) = (0.4, 1500, 800);
        let view = |xd: i32, xa: i32| {
            let mut v = vec![anchor(xa)];
            if xd < 2560 { v.push(g("Divine Orb", xd, 500)); }
            v
        };
        for _ in 0..40 {
            t += 0.45;
            x_div += 40;
            x_anchor += 40;
            tr.update(&view(x_div, x_anchor), t);
        }
        for _ in 0..40 {
            t += 0.45;
            x_div -= 40;
            x_anchor -= 40;
            assert!(tr.update(&view(x_div, x_anchor), t).confirmed.is_empty());
        }
    }

    #[test]
    fn shift_consensus_ignores_wrong_pairing() {
        let mut tr = DropTracker::new(900.0);
        let a = [("Exalted Orb", 300, 300), ("Exalted Orb", 420, 340), ("Divine Orb", 800, 500), ("Regal Orb", 600, 700)];
        let frame = |dx: i32, dy: i32| a.iter().map(|(n, x, y)| g(n, x + dx, y + dy)).collect::<Vec<_>>();
        tr.update(&frame(0, 0), 0.0);
        tr.update(&frame(0, 0), 0.4);
        assert!(tr.update(&frame(-45, -38), 0.8).confirmed.is_empty());
        assert_eq!((tr.cam_x.round(), tr.cam_y.round()), (-45.0, -38.0));
        assert_eq!(tr.tracks.len(), 4);
    }

    #[test]
    fn duplicate_reading_of_same_label_is_ignored() {
        let mut tr = DropTracker::new(1440.0);
        tr.update(&[det("Gold", 520, 676, 2481, Kind::Ground)], 0.0);
        tr.update(&[det("Gold", 520, 676, 2481, Kind::Ground), det("Gold", 521, 688, 2481, Kind::Ground)], 0.4);
        assert_eq!(tr.tracks.len(), 1);
    }

    #[test]
    fn adjacent_identical_labels_are_two_drops() {
        let mut tr = DropTracker::new(1440.0);
        let pile = [g("Chaos Orb", 600, 500), g("Chaos Orb", 600, 542)];
        tr.update(&pile, 0.0);
        assert_eq!(tr.update(&pile, 0.4).confirmed.len(), 2);
    }

    #[test]
    fn hover_flicker_does_not_split_the_track() {
        // Real bug: a ground label flipped between 'tooltip' and 'ground' and showed two badges.
        let mut tr = DropTracker::new(1440.0);
        let seq = [Kind::Hover, Kind::Hover, Kind::Ground, Kind::Hover, Kind::Ground, Kind::Hover, Kind::Hover];
        let mut ids = BTreeSet::new();
        for (i, k) in seq.iter().enumerate() {
            tr.update(&[det("Vaal Orb", 500, 500, if *k == Kind::Hover { 4 } else { 1 }, *k)], i as f64 * 0.3);
            ids.extend(tr.tracks.iter().map(|t| t.id));
        }
        assert_eq!(ids.len(), 1);
        assert_eq!((tr.tracks[0].kind, tr.tracks[0].qty), (Kind::Hover, 4));
    }

    #[test]
    fn session_totals() {
        let mut s = Session::default();
        s.add(DropEvent { name: "Divine Orb".into(), qty: 1, value_ex: Some(300.0), at: 0.0 });
        s.add(DropEvent { name: "Gold".into(), qty: 2481, value_ex: None, at: 0.0 });
        s.add(DropEvent { name: "Exalted Orb".into(), qty: 2, value_ex: Some(2.0), at: 0.0 });
        assert_eq!((s.drops, s.gold), (2, 2481));
        assert!((s.total_ex - 302.0).abs() < 1e-9);
    }

    #[test]
    fn a_stack_first_read_too_small_is_corrected_once() {
        let mut tr = DropTracker::new(1440.0);
        let mut see = |q: u32, t: f64| { let r = tr.update(&[det("Chaos Orb", 500, 500, q, Kind::Ground)], t); (r.confirmed.len(), r.grown.iter().map(|g| g.1).sum::<u32>()) };
        assert_eq!((see(1, 0.0), see(1, 0.3)), ((0, 0), (1, 0)));
        assert_eq!((see(20, 0.6), see(1, 0.9), see(20, 1.2)), ((0, 0), (0, 0), (0, 19)));
        assert_eq!((see(20, 1.5), see(20, 1.8)), ((0, 0), (0, 0)));
    }
}
