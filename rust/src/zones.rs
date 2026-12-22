//! Per-zone loot log: how long each visit took and what dropped in it. The value is what was *seen*
//! on the ground, picked up or not, so it is an upper bound on profit.
//!
//! Wealthy Exile ranks farming strategies by profit/hour and DivineFlow sells "map profit and
//! divines per hour"; LootLens already sees every drop and every zone change (Client.txt), so it
//! can compute the same thing from your own runs. History is appended to `~/.lootlens/zones.csv`.

use std::io::Write;
use std::path::PathBuf;

use crate::util::{app_dir, unix_now};

/// Visits shorter than this (portal hops, loading screens) are not worth logging.
pub const MIN_RUN_S: f64 = 20.0;

#[derive(Clone, Debug, PartialEq)]
pub struct ZoneRun {
    pub zone: String,
    pub start: f64, // unix seconds
    pub end: f64,
    pub value_ex: f64,
    pub drops: u32,
    pub gold: u64,
}

impl ZoneRun {
    pub fn seconds(&self) -> f64 {
        (self.end - self.start).max(0.0)
    }
    /// Exalted orbs per hour (0 for visits too short to extrapolate from).
    pub fn per_hour(&self) -> f64 {
        let s = self.seconds();
        if s < MIN_RUN_S { 0.0 } else { self.value_ex / (s / 3600.0) }
    }
    pub fn is_hideout(&self) -> bool {
        self.zone.to_lowercase().contains("hideout")
    }
}

pub struct ZoneTracker {
    pub current: Option<ZoneRun>,
    pub history: Vec<ZoneRun>, // oldest first, finished visits
    events: Vec<(f64, f64)>,   // (unix time, value_ex) of every counted drop this session
    path: Option<PathBuf>,
}

impl ZoneTracker {
    /// Sample history for screenshots (`LOOTLENS_SEED_ZONES=1`, test mode only).
    pub fn seeded(now: f64) -> Self {
        let mut t = Self::new();
        let runs = [("Canal Hideout", 1800.0, 240.0, 0.0, 0), ("Kedge Bay", 1500.0, 610.0, 1250.0, 14), ("Tavakai's Dream", 820.0, 505.0, 3890.0, 22),
                    ("Journey's End", 300.0, 380.0, 410.0, 6)];
        for (zone, ago, dur, val, drops) in runs {
            t.history.push(ZoneRun { zone: zone.into(), start: now - ago - dur, end: now - ago, value_ex: val, drops, gold: 0 });
        }
        t.current = Some(ZoneRun { zone: "Act 6".into(), start: now - 95.0, end: now, value_ex: 312.0, drops: 3, gold: 0 });
        t
    }

    /// In-memory only (tests).
    pub fn new() -> Self {
        Self { current: None, history: vec![], events: vec![], path: None }
    }

    /// Persisted in `~/.lootlens/zones.csv`; loads the last 200 visits.
    pub fn load() -> Self {
        let path = app_dir().join("zones.csv");
        let mut t = Self { current: None, history: vec![], events: vec![], path: Some(path.clone()) };
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines().skip(1) {
                if let Some(r) = parse_row(line) {
                    t.history.push(r);
                }
            }
            let n = t.history.len();
            t.history.drain(..n.saturating_sub(200));
        } else if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        t
    }

    /// The player entered `zone`: close the previous visit and start a new one.
    pub fn enter(&mut self, zone: &str, now: f64) {
        if let Some(mut run) = self.current.take() {
            run.end = now;
            if run.seconds() >= MIN_RUN_S {
                self.persist(&run);
                self.history.push(run);
            }
        }
        self.current = Some(ZoneRun { zone: zone.to_string(), start: now, end: now, value_ex: 0.0, drops: 0, gold: 0 });
    }

    pub fn add_drop(&mut self, value_ex: f64, gold: u32, now: f64) {
        if let Some(c) = self.current.as_mut() {
            c.value_ex += value_ex;
            c.gold += gold as u64;
            if value_ex > 0.0 {
                c.drops += 1;
            }
        }
        if value_ex > 0.0 {
            self.events.push((now, value_ex));
        }
    }

    /// The running visit with its end time brought up to `now`.
    pub fn live(&self, now: f64) -> Option<ZoneRun> {
        self.current.clone().map(|mut c| {
            c.end = now;
            c
        })
    }

    /// Total value of drops within the last `window_s` seconds.
    pub fn value_last(&self, window_s: f64, now: f64) -> f64 {
        self.events.iter().filter(|e| now - e.0 <= window_s).map(|e| e.1).sum::<f64>() + 0.0 // + 0.0: an empty f64 sum is -0.0
    }

    /// Value per hour over the last `window_s` (never extrapolates past the session start).
    pub fn rate_last(&self, window_s: f64, session_start: f64, now: f64) -> f64 {
        let span = window_s.min(now - session_start).max(60.0);
        self.value_last(window_s, now) / (span / 3600.0)
    }

    fn persist(&self, r: &ZoneRun) {
        let Some(p) = &self.path else { return };
        let new = !p.exists();
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            if new {
                let _ = writeln!(f, "start,end,zone,seconds,value_ex,drops,gold");
            }
            let _ = writeln!(f, "{:.0},{:.0},\"{}\",{:.0},{:.3},{},{}", r.start, r.end, r.zone.replace('"', ""), r.seconds(), r.value_ex, r.drops, r.gold);
        }
    }
}

impl Default for ZoneTracker {
    fn default() -> Self {
        Self::new()
    }
}

fn parse_row(line: &str) -> Option<ZoneRun> {
    // start,end,"zone",seconds,value_ex,drops,gold
    let (a, rest) = line.split_once(',')?;
    let (b, rest) = rest.split_once(',')?;
    let rest = rest.strip_prefix('"')?;
    let (zone, rest) = rest.split_once('"')?;
    let mut it = rest.trim_start_matches(',').split(',');
    let _secs = it.next()?;
    Some(ZoneRun { zone: zone.to_string(), start: a.parse().ok()?, end: b.parse().ok()?, value_ex: it.next()?.parse().ok()?, drops: it.next()?.parse().ok()?, gold: it.next()?.parse().ok()? })
}

pub fn fmt_duration(s: f64) -> String {
    let s = s.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

pub fn fmt_ago(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        _ => format!("{} h ago", s / 3600),
    }
}

#[allow(dead_code)]
pub fn _now() -> f64 {
    unix_now()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visits_are_closed_on_zone_change_and_short_ones_dropped() {
        let mut z = ZoneTracker::new();
        z.enter("Canal Hideout", 1000.0);
        z.enter("Kedge Bay", 1010.0); // 10 s in the hideout: too short, not logged
        assert!(z.history.is_empty());
        z.add_drop(300.0, 0, 1100.0);
        z.add_drop(5.0, 0, 1200.0);
        z.add_drop(0.0, 2481, 1210.0); // gold only
        z.enter("Canal Hideout", 1610.0);
        assert_eq!(z.history.len(), 1);
        let r = &z.history[0];
        assert_eq!((r.zone.as_str(), r.drops, r.gold), ("Kedge Bay", 2, 2481));
        assert!((r.value_ex - 305.0).abs() < 1e-9);
        assert!((r.seconds() - 600.0).abs() < 1e-9);
        assert!((r.per_hour() - 1830.0).abs() < 1e-6); // 305 ex in 10 minutes
        assert_eq!(z.current.as_ref().unwrap().zone, "Canal Hideout");
        assert!(z.history[0].per_hour() > 0.0 && !z.history[0].is_hideout());
    }

    #[test]
    fn windows_and_rates() {
        let mut z = ZoneTracker::new();
        z.enter("A", 0.0);
        z.add_drop(100.0, 0, 100.0); // 2h ago
        z.add_drop(60.0, 0, 7000.0); // ~10 min ago
        z.add_drop(30.0, 0, 7100.0);
        let now = 7600.0;
        assert_eq!(z.value_last(3600.0, now), 90.0);
        assert_eq!(z.value_last(3.0 * 3600.0, now), 190.0);
        // session is only 7600 s old, so a 3 h window is not extrapolated: 190 ex / (7600/3600 h)
        assert!((z.rate_last(3.0 * 3600.0, 0.0, now) - 190.0 / (7600.0 / 3600.0)).abs() < 1e-6);
        assert_eq!(z.live(now).unwrap().end, now);
    }

    #[test]
    fn csv_round_trip() {
        let r = ZoneRun { zone: "Kedge Bay".into(), start: 1000.0, end: 1600.0, value_ex: 305.5, drops: 7, gold: 2481 };
        let line = format!("{:.0},{:.0},\"{}\",{:.0},{:.3},{},{}", r.start, r.end, r.zone, r.seconds(), r.value_ex, r.drops, r.gold);
        assert_eq!(parse_row(&line), Some(r));
        assert!(parse_row("garbage").is_none());
    }

    #[test]
    fn formatting() {
        assert_eq!(fmt_duration(192.0), "3:12");
        assert_eq!(fmt_duration(3725.0), "1:02:05");
        assert_eq!(fmt_ago(30.0), "just now");
        assert_eq!(fmt_ago(300.0), "5 min ago");
        assert_eq!(fmt_ago(7300.0), "2 h ago");
    }
}
