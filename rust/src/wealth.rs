//! Stash wealth tracking: what each stash tab was worth the last time you looked, and what changed.
//!
//! The idea is Wealthy Exile's wealth tracker, done from the screen instead of the account API:
//! whenever a stash tab is open its priced items (unit price x stack count) are summed, and the
//! total is remembered per tab in `~/.lootlens/wealth.json`.
//!
//! **Tab identity is by content, not by position.** The game does not label the open tab in a way
//! that is safe to read for every tab colour, so a tab is recognised by *what is in it*: the set of
//! (cell, item) pairs of its priced items. A new scan belongs to the stored tab it overlaps most
//! (Jaccard >= `SAME_TAB`), otherwise it is a new tab. Moving a few items around keeps the identity;
//! tabs with almost nothing in them are the weak case (they can be merged), which is acceptable
//! because they are worth almost nothing.
//!
//! A *visit* is a stretch of observations with less than `VISIT_GAP_S` between them; the change
//! shown for a tab is its value now minus its value at the end of the previous visit.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;

use crate::stash::{CellMark, PanelSummary};

const SAME_TAB: f64 = 0.55;
const VISIT_GAP_S: f64 = 90.0;
const MAX_TABS: usize = 40;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TabRecord {
    /// The tab's most valuable stack, e.g. "321x Chaos Orb": the handle you recognise a tab by.
    pub label: String,
    pub value_ex: f64,
    /// Value at the end of the previous visit (equal to `value_ex` for a tab seen for the first time).
    pub since_ex: f64,
    pub priced: usize,
    pub unpriced: usize,
    pub lower_bound: bool,
    /// Unix time of the last observation.
    pub seen: f64,
    sig: Vec<String>,
}

impl TabRecord {
    pub fn change_ex(&self) -> f64 {
        self.value_ex - self.since_ex
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct Wealth {
    pub tabs: Vec<TabRecord>,
    pub inventory_ex: f64,
    pub inventory_seen: f64,
    #[serde(skip)]
    path: Option<PathBuf>,
    #[serde(skip)]
    dirty: bool,
    #[serde(skip)]
    last_save: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Totals {
    pub tabs: usize,
    pub stash_ex: f64,
    pub inventory_ex: f64,
    pub change_ex: f64,
}

fn signature(marks: &[&CellMark]) -> Vec<String> {
    let mut v: Vec<String> = marks.iter().map(|m| format!("r{}c{}:{}", m.row, m.col, m.name)).collect();
    v.sort();
    v
}

fn jaccard(a: &[String], b: &[String]) -> f64 {
    let (sa, sb): (HashSet<&String>, HashSet<&String>) = (a.iter().collect(), b.iter().collect());
    let inter = sa.intersection(&sb).count() as f64;
    let union = sa.union(&sb).count() as f64;
    if union == 0.0 { 0.0 } else { inter / union }
}

fn label_of(sum: &PanelSummary) -> String {
    match sum.top.first() {
        Some((name, qty, _)) if *qty > 1 => format!("{qty}\u{00d7} {name}"),
        Some((name, _, _)) => name.clone(),
        None => "empty".into(),
    }
}

impl Wealth {
    /// Sample data for screenshots (`LOOTLENS_SEED_ZONES=1`, test mode only).
    pub fn seeded(now: f64) -> Self {
        let tab = |label: &str, value: f64, since: f64, priced, unpriced, lower, ago: f64| TabRecord {
            label: label.into(), value_ex: value, since_ex: since, priced, unpriced, lower_bound: lower, seen: now - ago, sig: vec![],
        };
        Wealth {
            tabs: vec![tab("2\u{00d7} Divine Orb", 910.0, 640.0, 31, 4, false, 300.0), tab("15\u{00d7} Liquid Verisium", 920.0, 1010.0, 42, 9, false, 4000.0),
                       tab("120\u{00d7} Chaos Orb", 1560.0, 1490.0, 38, 2, false, 9000.0)],
            inventory_ex: 36.0, inventory_seen: now - 300.0, ..Default::default()
        }
    }

    /// Load `~/.lootlens/wealth.json` (a missing or damaged file starts empty).
    pub fn load() -> Self {
        let path = crate::util::app_dir().join("wealth.json");
        let mut w: Wealth = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        w.path = Some(path);
        w
    }

    /// Persist if something changed (at most every few seconds). Never writes without a path (tests).
    pub fn save_if_due(&mut self, now: f64, force: bool) {
        let Some(path) = self.path.clone() else { return };
        if !self.dirty || (!force && now - self.last_save < 5.0) {
            return;
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
                self.dirty = false;
                self.last_save = now;
            }
        }
    }

    /// Record an observation of an open stash tab. Returns the index of the tab it was filed under.
    pub fn observe_stash(&mut self, sum: &PanelSummary, marks: &[&CellMark], now: f64) -> Option<usize> {
        if sum.priced == 0 {
            return None; // nothing to identify the tab by (and nothing worth tracking)
        }
        let sig = signature(marks);
        let best = self.tabs.iter().enumerate()
            .map(|(i, t)| (i, jaccard(&t.sig, &sig)))
            .filter(|&(_, j)| j >= SAME_TAB)
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
        let idx = match best {
            Some((i, _)) => {
                let t = &mut self.tabs[i];
                if now - t.seen > VISIT_GAP_S {
                    t.since_ex = t.value_ex; // a new visit: remember where the last one ended
                }
                i
            }
            None => {
                if self.tabs.len() >= MAX_TABS {
                    let oldest = self.tabs.iter().enumerate().min_by(|a, b| a.1.seen.partial_cmp(&b.1.seen).unwrap()).map(|(i, _)| i).unwrap();
                    self.tabs.remove(oldest);
                }
                self.tabs.push(TabRecord {
                    label: String::new(), value_ex: sum.total_ex, since_ex: sum.total_ex, priced: 0, unpriced: 0,
                    lower_bound: false, seen: now, sig: vec![],
                });
                self.tabs.len() - 1
            }
        };
        let t = &mut self.tabs[idx];
        t.label = label_of(sum);
        t.value_ex = sum.total_ex;
        t.priced = sum.priced;
        t.unpriced = sum.unpriced;
        t.lower_bound = sum.lower_bound();
        t.sig = sig;
        t.seen = now;
        self.dirty = true;
        Some(idx)
    }

    pub fn observe_inventory(&mut self, sum: &PanelSummary, now: f64) {
        self.inventory_ex = sum.total_ex;
        self.inventory_seen = now;
        self.dirty = true;
    }

    pub fn forget_all(&mut self) {
        self.tabs.clear();
        self.inventory_ex = 0.0;
        self.dirty = true;
    }

    pub fn forget(&mut self, idx: usize) {
        if idx < self.tabs.len() {
            self.tabs.remove(idx);
            self.dirty = true;
        }
    }

    pub fn totals(&self) -> Totals {
        Totals {
            tabs: self.tabs.len(),
            stash_ex: self.tabs.iter().map(|t| t.value_ex).sum(),
            inventory_ex: self.inventory_ex,
            change_ex: self.tabs.iter().map(|t| t.change_ex()).sum(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digits::Count;

    fn mark(row: usize, col: usize, name: &str, qty: u32, unit: f64) -> CellMark {
        CellMark {
            x: 0.0, y: 0.0, size: 70.0, col, row, panel: 0, name: name.into(), count: Count::Value(qty), qty, unit_ex: unit,
            value_ex: unit * qty as f64, max_ex: unit * qty as f64, ties: 1, score: 0.9,
        }
    }

    fn scan(marks: &[CellMark]) -> (PanelSummary, Vec<&CellMark>) {
        let mut s = PanelSummary::default();
        for m in marks {
            s.priced += 1;
            s.total_ex += m.value_ex;
        }
        let mut top: Vec<&CellMark> = marks.iter().collect();
        top.sort_by(|a, b| b.value_ex.partial_cmp(&a.value_ex).unwrap());
        s.top = top.iter().take(3).map(|m| (m.name.clone(), m.qty, m.value_ex)).collect();
        (s, marks.iter().collect())
    }

    #[test]
    fn same_tab_keeps_identity_when_a_few_items_change_and_reports_the_change() {
        let mut w = Wealth::default();
        let a = vec![mark(0, 0, "Chaos Orb", 100, 1.0), mark(0, 1, "Exalted Orb", 10, 2.0), mark(0, 2, "Divine Orb", 3, 300.0),
                     mark(1, 0, "Orb of Alchemy", 20, 0.1), mark(1, 1, "Regal Orb", 5, 0.5)];
        let (sum, refs) = scan(&a);
        w.observe_stash(&sum, &refs, 1000.0);
        assert_eq!(w.tabs.len(), 1);
        assert_eq!(w.tabs[0].change_ex(), 0.0);
        assert_eq!(w.tabs[0].label, "3\u{00d7} Divine Orb");

        // later visit: one stack grew, one new item, everything else in place
        let mut b = a.clone();
        b[0] = mark(0, 0, "Chaos Orb", 160, 1.0);
        b.push(mark(2, 0, "Vaal Orb", 2, 4.0));
        let (sum, refs) = scan(&b);
        w.observe_stash(&sum, &refs, 5000.0);
        assert_eq!(w.tabs.len(), 1, "same tab");
        assert!((w.tabs[0].change_ex() - 68.0).abs() < 1e-9, "{}", w.tabs[0].change_ex()); // +60 chaos, +8 vaal
        // observations within one visit do not reset the baseline
        let (sum, refs) = scan(&b);
        w.observe_stash(&sum, &refs, 5010.0);
        assert!((w.tabs[0].change_ex() - 68.0).abs() < 1e-9);
    }

    #[test]
    fn a_different_tab_is_filed_separately_and_totals_add_up() {
        let mut w = Wealth::default();
        let currency = vec![mark(0, 0, "Chaos Orb", 100, 1.0), mark(0, 1, "Exalted Orb", 10, 2.0), mark(0, 2, "Divine Orb", 3, 300.0)];
        let fragments = vec![mark(0, 0, "Breach Splinter", 50, 0.2), mark(3, 4, "Simulacrum Splinter", 30, 0.3), mark(5, 5, "Ancient Jawbone", 1, 40.0)];
        for (t, tab) in [(100.0, &currency), (400.0, &fragments)] {
            let (sum, refs) = scan(tab);
            w.observe_stash(&sum, &refs, t);
        }
        assert_eq!(w.tabs.len(), 2);
        let (inv, _) = scan(&[mark(0, 0, "Chaos Orb", 7, 1.0)]);
        w.observe_inventory(&inv, 500.0);
        let t = w.totals();
        assert_eq!(t.tabs, 2);
        assert!((t.stash_ex - (100.0 + 20.0 + 900.0 + 10.0 + 9.0 + 40.0)).abs() < 1e-9);
        assert_eq!(t.inventory_ex, 7.0);
    }

    #[test]
    fn empty_scan_is_ignored_and_the_file_round_trips() {
        let mut w = Wealth::default();
        assert!(w.observe_stash(&PanelSummary::default(), &[], 1.0).is_none());
        let a = vec![mark(0, 0, "Chaos Orb", 100, 1.0), mark(0, 1, "Exalted Orb", 10, 2.0)];
        let (sum, refs) = scan(&a);
        w.observe_stash(&sum, &refs, 1.0);
        let text = serde_json::to_string(&w).unwrap();
        let back: Wealth = serde_json::from_str(&text).unwrap();
        assert_eq!(back.tabs.len(), 1);
        assert_eq!(back.tabs[0].value_ex, 120.0);
        // and it is still recognised as the same tab after a reload
        let mut back = back;
        back.observe_stash(&sum, &refs, 1000.0);
        assert_eq!(back.tabs.len(), 1);
    }
}
