//! What you actually made: the change in what your inventory is worth while you are out farming.
//!
//! "Loot seen on the ground" (`zones.rs`) overstates income, because you do not pick everything up. The
//! honest figure is what ended up in your bags. Whenever the inventory is visible its priced items are
//! compared with the previous look:
//!
//! - you were on a map since the previous look: what is new is income; what is missing was used up, but
//!   only if you never left the map (otherwise you dropped it off);
//! - you never left town or the hideout: items are only moving between bags, stash and trades. A quick grab
//!   from the stash looks exactly like loot, so nothing is recorded. Sales and crafting there are not seen.
//!
//! Opening the stash shows the inventory too, so loot is booked at the latest when you come to drop it off.
//! A reading only counts when two looks in a row agree, which filters out animations and items in the hand.
//! The first look after the app starts is a starting point, not income.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::digits::Count;
use crate::stash::CellMark;

const KEEP_S: f64 = 48.0 * 3600.0;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Gain {
    pub at: f64, // unix seconds
    pub name: String,
    pub qty: i64, // negative: spent
    pub ex: f64,  // value when it happened
}

/// Item name -> (count, unit price in exalted). `None` as count: a stack size could not be read.
type Bag = BTreeMap<String, (Option<u32>, f64)>;

#[derive(Default)]
pub struct Earnings {
    gains: Vec<Gain>,
    bag: Option<Bag>,        // last accepted look
    outside: bool,           // on a map right now
    farmed: bool,            // on a map at some point since that look
    hub: bool,               // this area has a stash (the entrance of a trial), so it counts as home
    home: bool,              // in town or hideout at some point since that look
    pending: Option<(Bag, bool)>, // a look waiting for a second one that agrees
    path: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Window {
    pub gained_ex: f64,
    pub spent_ex: f64, // positive number
}

impl Window {
    pub fn net_ex(&self) -> f64 {
        self.gained_ex - self.spent_ex
    }
}

fn bag_of(marks: &[&CellMark]) -> Bag {
    let mut b = Bag::new();
    for m in marks {
        let e = b.entry(m.name.clone()).or_insert((Some(0), m.unit_ex));
        e.0 = match (e.0, m.count) {
            (Some(n), c) if c != Count::Unreadable => Some(n + m.qty),
            _ => None,
        };
    }
    b
}

fn same(a: &Bag, b: &Bag) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|((n, x), (m, y))| n == m && x.0 == y.0)
}

impl Earnings {
    pub fn load() -> Self {
        let path = crate::util::app_dir().join("earnings.json");
        let gains = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Self { gains, path: Some(path), ..Default::default() }
    }

    /// Sample data for screenshots (test mode only).
    pub fn seeded(now: f64) -> Self {
        let g = |ago: f64, name: &str, qty: i64, ex: f64| Gain { at: now - ago, name: name.into(), qty, ex };
        Self { gains: vec![g(5200.0, "Divine Orb", 1, 299.8), g(3000.0, "Chaos Orb", 14, 152.6), g(1900.0, "Liquid Verisium", 5, 86.0), g(700.0, "Exalted Orb", -20, -20.0)], ..Default::default() }
    }

    /// Where the player is now: `safe` = town or hideout.
    pub fn zone(&mut self, safe: bool) {
        let safe = safe || self.hub;
        self.outside = !safe;
        self.farmed |= !safe;
        self.home |= safe;
    }

    /// A new area was entered.
    pub fn entered(&mut self) {
        self.hub = false;
    }

    /// One look at the inventory. `marks` are its priced items. Returns what was booked, if anything.
    pub fn observe(&mut self, marks: &[&CellMark], stash_open: bool, now: f64) -> Vec<Gain> {
        let bag = bag_of(marks);
        let agreed = self.pending.as_ref().is_some_and(|(p, open)| *open == stash_open && same(p, &bag));
        if !agreed {
            self.pending = Some((bag, stash_open));
            return vec![];
        }
        let mut booked = vec![];
        let mut next = bag.clone();
        if let (Some(old), true) = (&self.bag, self.farmed) {
            let names: std::collections::BTreeSet<&String> = old.keys().chain(bag.keys()).collect();
            for n in names {
                let (a, b) = (old.get(n), bag.get(n));
                let unit = b.or(a).map_or(0.0, |e| e.1);
                let (Some(qa), Some(qb)) = (a.map_or(Some(0), |e| e.0), b.map_or(Some(0), |e| e.0)) else {
                    // unreadable now: keep the last known count, so the change is booked once it is readable again
                    if let (Some(Some(q)), Some(slot)) = (a.map(|e| e.0), next.get_mut(n)) {
                        slot.0 = Some(q);
                    }
                    continue;
                };
                let d = qb as i64 - qa as i64;
                if d > 0 || (d < 0 && !stash_open && !self.home) {
                    booked.push(Gain { at: now, name: n.clone(), qty: d, ex: d as f64 * unit });
                }
            }
        }
        if stash_open {
            self.hub = true; // wherever a stash is, taking things out of it is not income
            self.outside = false;
        }
        self.bag = Some(next);
        self.farmed = self.outside;
        self.home = !self.outside;
        if !booked.is_empty() {
            self.gains.retain(|g| now - g.at <= KEEP_S);
            self.gains.extend(booked.iter().cloned());
            self.save();
        }
        booked
    }

    pub fn window(&self, seconds: f64, now: f64) -> Window {
        let mut w = Window::default();
        for g in self.gains.iter().filter(|g| now - g.at <= seconds) {
            if g.ex > 0.0 { w.gained_ex += g.ex } else { w.spent_ex -= g.ex }
        }
        w
    }

    /// Biggest contributors in the window: (name, net count, net value), best first.
    pub fn by_item(&self, seconds: f64, now: f64) -> Vec<(String, i64, f64)> {
        let mut m: BTreeMap<&str, (i64, f64)> = BTreeMap::new();
        for g in self.gains.iter().filter(|g| now - g.at <= seconds) {
            let e = m.entry(&g.name).or_default();
            e.0 += g.qty;
            e.1 += g.ex;
        }
        let mut v: Vec<_> = m.into_iter().filter(|(_, e)| e.0 != 0).map(|(n, e)| (n.to_string(), e.0, e.1)).collect();
        v.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap());
        v
    }

    fn save(&self) {
        let Some(p) = &self.path else { return };
        if let Ok(t) = serde_json::to_string(&self.gains) {
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, t).is_ok() {
                let _ = std::fs::rename(&tmp, p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(name: &str, count: Count, unit: f64) -> CellMark {
        CellMark { x: 0.0, y: 0.0, size: 70.0, col: 0, row: 0, panel: 1, name: name.into(), count, qty: count.qty(), unit_ex: unit,
                   value_ex: unit * count.qty() as f64, max_ex: 0.0, ties: 1, score: 0.9 }
    }

    /// Two agreeing looks.
    fn look(e: &mut Earnings, items: &[(&str, Count, f64)], stash: bool, now: f64) -> Vec<Gain> {
        let m: Vec<CellMark> = items.iter().map(|i| mark(i.0, i.1, i.2)).collect();
        let r: Vec<&CellMark> = m.iter().collect();
        let first = e.observe(&r, stash, now);
        assert!(first.is_empty(), "a single look must not book anything");
        e.observe(&r, stash, now)
    }

    #[test]
    fn loot_is_income_and_dropping_it_off_is_not() {
        let mut e = Earnings::default();
        let v = Count::Value;
        assert!(look(&mut e, &[("Chaos Orb", v(10), 11.0)], false, 0.0).is_empty()); // starting point
        e.entered();
        e.zone(false);
        e.zone(true);
        // back from a map: the stash opens with the loot still in the bags
        let b = look(&mut e, &[("Chaos Orb", v(14), 11.0), ("Divine Orb", Count::Single, 300.0)], true, 1000.0);
        assert_eq!(b.len(), 2);
        assert!((e.window(3600.0, 1000.0).net_ex() - 344.0).abs() < 1e-9);
        // everything goes into the stash, then something is taken out again
        assert!(look(&mut e, &[], true, 1010.0).is_empty());
        assert!(look(&mut e, &[("Exalted Orb", v(20), 1.0)], true, 1020.0).is_empty());
        // on a map, nothing changed; then five exalts are used up
        e.entered();
        e.zone(false);
        assert!(look(&mut e, &[("Exalted Orb", v(20), 1.0)], false, 1030.0).is_empty());
        look(&mut e, &[("Exalted Orb", v(15), 1.0)], false, 1100.0);
        let w = e.window(3600.0, 1100.0);
        assert!((w.gained_ex - 344.0).abs() < 1e-9 && (w.spent_ex - 5.0).abs() < 1e-9);
        // the window moves on
        assert_eq!(e.window(3600.0, 4650.0), Window { gained_ex: 0.0, spent_ex: 5.0 });
        assert_eq!(e.by_item(7200.0, 1100.0)[0], ("Divine Orb".into(), 1, 300.0));
    }

    #[test]
    fn unreadable_stacks_wait_until_they_can_be_read() {
        let mut e = Earnings::default();
        let v = Count::Value;
        e.entered();
        e.zone(false);
        look(&mut e, &[("Chaos Orb", v(10), 10.0)], false, 0.0);
        assert!(look(&mut e, &[("Chaos Orb", Count::Unreadable, 10.0)], false, 10.0).is_empty()); // 18: has an 8
        let b = look(&mut e, &[("Chaos Orb", v(21), 10.0)], false, 20.0);
        assert_eq!((b[0].qty, b[0].ex), (11, 110.0));
    }

    #[test]
    fn moving_currency_around_in_the_hideout_is_not_income() {
        let mut e = Earnings::default();
        let v = Count::Value;
        e.zone(true);
        look(&mut e, &[], false, 0.0);
        // seen live: 214 chaos and 10 divines taken from the stash before it was looked at, put back 40 s later
        assert!(look(&mut e, &[("Chaos Orb", v(214), 10.9), ("Divine Orb", v(10), 299.8)], true, 60.0).is_empty());
        assert!(look(&mut e, &[], false, 100.0).is_empty());
        // loot counts even when the stash was open on both looks around the map
        look(&mut e, &[], true, 110.0);
        e.entered();
        e.zone(false);
        e.zone(true);
        assert_eq!(look(&mut e, &[("Divine Orb", Count::Single, 299.8)], true, 900.0).len(), 1);
    }

    #[test]
    fn a_stash_at_the_entrance_of_a_trial_is_not_loot() {
        let mut e = Earnings::default();
        let v = Count::Value;
        e.zone(true);
        look(&mut e, &[], false, 0.0);
        e.entered();
        e.zone(false); // an area not known to be safe
        look(&mut e, &[], true, 10.0);
        e.zone(false);
        assert!(look(&mut e, &[("Chaos Orb", v(50), 11.0)], true, 20.0).is_empty());
        e.zone(false);
        assert!(look(&mut e, &[("Chaos Orb", v(60), 11.0)], false, 30.0).is_empty());
        // inside the trial loot counts again
        e.entered();
        e.zone(false);
        assert_eq!(look(&mut e, &[("Chaos Orb", v(65), 11.0)], false, 40.0)[0].qty, 5);
    }

    #[test]
    fn a_flickering_reading_is_not_booked() {
        let mut e = Earnings::default();
        e.zone(false);
        let (a, b) = (mark("Chaos Orb", Count::Value(5), 10.0), mark("Divine Orb", Count::Single, 300.0));
        for i in 0..6 {
            let m = if i % 2 == 0 { vec![&a] } else { vec![&a, &b] };
            assert!(e.observe(&m, false, i as f64).is_empty());
        }
        assert_eq!(e.window(1e9, 10.0), Window::default());
    }
}
