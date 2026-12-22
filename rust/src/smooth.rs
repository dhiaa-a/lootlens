//! Camera-speed estimation and badge position smoothing.
//!
//! * [`VelocityEstimator`]: camera speed from cumulative camera position over a
//!   sliding window (differencing consecutive frames over irregular gaps is
//!   very noisy). With DXGI present-timestamps the frame times are exact.
//! * [`BadgeSmoother`]: dead reckoning corrected by measurements. Each badge
//!   moves continuously at camera speed on every paint and is gently pulled
//!   towards the newest measurement, so there are no jumps when a measurement
//!   arrives and no overshoot when the camera turns.

use std::collections::{HashMap, VecDeque};

pub struct VelocityEstimator {
    window_s: f64,
    min_samples: usize,
    cx: f64,
    cy: f64,
    s: VecDeque<(f64, f64, f64)>,
}

impl VelocityEstimator {
    pub fn new(window_s: f64, min_samples: usize) -> Self {
        Self { window_s, min_samples, cx: 0.0, cy: 0.0, s: VecDeque::new() }
    }

    pub fn reset(&mut self) {
        self.cx = 0.0;
        self.cy = 0.0;
        self.s.clear();
    }

    /// Add the camera displacement seen at time `t`; returns (vx, vy) in px/s.
    pub fn add(&mut self, t: f64, dx: f64, dy: f64) -> (f64, f64) {
        self.cx += dx;
        self.cy += dy;
        self.s.push_back((t, self.cx, self.cy));
        while self.s.len() > 2 && t - self.s[0].0 > self.window_s {
            self.s.pop_front();
        }
        if self.s.len() < self.min_samples {
            return (0.0, 0.0);
        }
        let (t0, x0, y0) = self.s[0];
        let span = t - t0;
        if span < 0.03 {
            return (0.0, 0.0);
        }
        ((self.cx - x0) / span, (self.cy - y0) / span)
    }
}

impl Default for VelocityEstimator {
    fn default() -> Self {
        Self::new(0.09, 3)
    }
}

/// Minimal view of a followed item for the smoother.
pub struct SmoothInput {
    pub id: u64,
    pub x: f64,
    pub y: f64,
    pub hover: bool,
}

pub struct BadgeSmoother {
    pub tau: f64,
    pub latency: f64, // extra look-ahead (s); user-tunable
    pub max_stale: f64,
    pub snap_px: f64,
    pos: HashMap<u64, (f64, f64)>,
    t: Option<f64>,
}

impl BadgeSmoother {
    pub fn new() -> Self {
        Self { tau: 0.030, latency: 0.0, max_stale: 0.12, snap_px: 80.0, pos: HashMap::new(), t: None }
    }

    pub fn update(&mut self, now: f64, frame_t: f64, vx: f64, vy: f64, items: &[SmoothInput]) -> HashMap<u64, (f64, f64)> {
        let dt = self.t.map_or(0.0, |t| (now - t).clamp(0.0, 0.05));
        self.t = Some(now);
        let age = (now - frame_t).clamp(0.0, self.max_stale);
        let fresh = (now - frame_t) <= self.max_stale; // stalled tracker: don't coast on stale speed
        let k = if dt > 0.0 { 1.0 - (-dt / self.tau).exp() } else { 1.0 };
        let mut out = HashMap::with_capacity(items.len());
        for it in items {
            let (tx, ty, ax, ay);
            if it.hover {
                // tooltips follow the cursor, not the camera
                (tx, ty, ax, ay) = (it.x, it.y, 0.0, 0.0);
            } else {
                let lead = (age + self.latency).max(0.0);
                (tx, ty) = (it.x + vx * lead, it.y + vy * lead);
                (ax, ay) = if fresh { (vx * dt, vy * dt) } else { (0.0, 0.0) };
            }
            let p = match self.pos.get(&it.id) {
                Some(&(ox, oy)) if (tx - ox).abs() <= self.snap_px && (ty - oy).abs() <= self.snap_px => {
                    let (x, y) = (ox + ax, oy + ay);
                    (x + (tx - x) * k, y + (ty - y) * k)
                }
                _ => (tx, ty), // new or teleported: snap
            };
            out.insert(it.id, p);
        }
        self.pos = out.clone();
        out
    }
}

impl Default for BadgeSmoother {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tiny deterministic RNG so tests need no extra crate.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as f64) / ((1u64 << 31) as f64)
        }
        fn pick<T: Copy>(&mut self, v: &[T]) -> T {
            v[(self.next() * v.len() as f64) as usize % v.len()]
        }
        fn gauss(&mut self, sd: f64) -> f64 {
            ((0..12).map(|_| self.next()).sum::<f64>() - 6.0) * sd
        }
    }

    #[test]
    fn velocity_is_stable_with_irregular_frame_times() {
        let mut rnd = Lcg(1);
        let (mut est, mut t, mut prev, mut vs) = (VelocityEstimator::default(), 0.0f64, 0.0f64, vec![]);
        for _ in 0..150 {
            t += rnd.pick(&[0.008, 0.012, 0.017, 0.017, 0.022, 0.031]);
            let frame_time = (t / 0.0167).floor() * 0.0167; // latest game frame shown
            let pos = 600.0 * frame_time;
            vs.push(est.add(t, pos - prev, 0.0).0);
            prev = pos;
        }
        let tail = &vs[40..];
        let mean = tail.iter().sum::<f64>() / tail.len() as f64;
        let sd = (tail.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / tail.len() as f64).sqrt();
        assert!((mean - 600.0).abs() < 60.0 && sd < 90.0, "mean {mean} sd {sd}");
    }

    #[test]
    fn velocity_stops_quickly() {
        let (mut est, mut t, mut v) = (VelocityEstimator::default(), 0.0, 0.0);
        for _ in 0..20 {
            t += 0.0167;
            v = est.add(t, 10.0, 0.0).0;
        }
        assert!(v > 500.0);
        for _ in 0..8 {
            t += 0.0167;
            v = est.add(t, 0.0, 0.0).0;
        }
        assert!(v.abs() < 80.0, "{v}");
    }

    fn cam(t: f64) -> f64 {
        // cruise at 600 px/s, brake, hold, reverse
        if t < 1.0 { 600.0 * t }
        else if t < 1.4 { 600.0 + 600.0 * (t - 1.0) - 750.0 * (t - 1.0).powi(2) }
        else if t < 1.8 { 600.0 + 600.0 * 0.4 - 750.0 * 0.16 }
        else { 600.0 + 600.0 * 0.4 - 750.0 * 0.16 - 500.0 * (t - 1.8) }
    }

    /// (mean err, p95 err, mean jerk, p95 jerk) for a drawing strategy.
    fn simulate(strategy: &str) -> (f64, f64, f64, f64) {
        let mut rnd = Lcg(3);
        let (mut est, mut sm) = (VelocityEstimator::default(), BadgeSmoother::new());
        let world = 5000.0;
        let (mut t, mut next_tick, mut next_paint) = (0.0f64, 0.0f64, 0.0f64);
        let (mut meas, mut frame_t, mut v, mut prev_cam) = (world - cam(0.0), 0.0, 0.0, cam(0.0));
        let (mut errs, mut steps, mut last): (Vec<f64>, Vec<f64>, Option<f64>) = (vec![], vec![], None);
        while t < 2.6 {
            if t >= next_tick {
                let ft = (t / 0.0167).floor() * 0.0167;
                let c = cam(ft);
                meas = world - c + rnd.gauss(0.3);
                v = est.add(t, -(c - prev_cam), 0.0).0;
                prev_cam = c;
                frame_t = t;
                next_tick = t + rnd.pick(&[0.008, 0.012, 0.017, 0.017, 0.022, 0.031]);
            }
            if t >= next_paint {
                let disp = if strategy == "capped" {
                    meas + v * (t - frame_t).min(0.014)
                } else {
                    sm.update(t, frame_t, v, 0.0, &[SmoothInput { id: 1, x: meas, y: 0.0, hover: false }])[&1].0
                };
                errs.push((disp - (world - cam(t))).abs());
                if let Some(l) = last { steps.push(disp - l); }
                last = Some(disp);
                next_paint = t + 0.0091;
            }
            t += 0.001;
        }
        let errs = &errs[20..];
        let steps = &steps[20..];
        let jerk: Vec<f64> = steps.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
        let p95 = |v: &[f64]| { let mut s = v.to_vec(); s.sort_by(|a, b| a.partial_cmp(b).unwrap()); s[(s.len() as f64 * 0.95) as usize] };
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        (mean(errs), p95(errs), mean(&jerk), p95(&jerk))
    }

    #[test]
    fn dead_reckoning_beats_capped_prediction() {
        let (old, new) = (simulate("capped"), simulate("smooth"));
        println!("capped  : err mean {:.2} p95 {:.2} | jerk mean {:.2} p95 {:.2}", old.0, old.1, old.2, old.3);
        println!("smoothed: err mean {:.2} p95 {:.2} | jerk mean {:.2} p95 {:.2}", new.0, new.1, new.2, new.3);
        assert!(new.2 < 0.6 * old.2, "{old:?} vs {new:?}"); // visibly less jerky
        assert!(new.1 < 12.0); // and still glued to the label
    }
}
