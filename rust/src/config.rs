//! User configuration. Same JSON file and keys as the Python build
//! (`~/.lootlens/config.json`), so both versions share settings.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::util::app_dir;

pub const UNITS: [&str; 3] = ["exalted", "chaos", "divine"];
pub const MIN_SHOW_PRESETS: [(f64, &str); 7] =
    [(0.0, "ex"), (1.0, "ex"), (10.0, "ex"), (50.0, "ex"), (1.0, "div"), (5.0, "div"), (20.0, "div")];

pub const DEFAULT_MASKS: [[f32; 4]; 7] = [
    [0.00, 0.86, 1.00, 1.00], // life/mana orbs, flasks, skill bar, XP bar
    [0.00, 0.66, 0.47, 0.86], // chat lines (they wrap far right) + life/shield numbers
    [0.86, 0.72, 1.00, 0.86], // mana/spirit numbers
    [0.84, 0.00, 1.00, 0.27], // minimap
    [0.80, 0.27, 1.00, 0.47], // quest tracker
    [0.00, 0.00, 0.16, 0.26], // buffs, party frames
    [0.30, 0.00, 0.70, 0.11], // zone name banner
];

#[derive(Clone, Copy, Debug, Default)]
pub struct Rates {
    pub exalted: f64, // exalted orbs per divine
    pub chaos: f64,   // chaos orbs per divine
}

pub fn to_exalted(value: f64, unit: &str, rates: &Rates) -> f64 {
    let ex_per_div = if rates.exalted > 0.0 { rates.exalted } else { 1.0 };
    match unit {
        "div" => value * ex_per_div,
        "c" => value * ex_per_div / if rates.chaos > 0.0 { rates.chaos } else { 1.0 },
        _ => value,
    }
}

pub fn fmt_threshold(value: f64, unit: &str) -> String {
    if value <= 0.0 {
        return "everything".into();
    }
    let u = match unit {
        "c" => "chaos",
        "div" => "div",
        _ => "ex",
    };
    format!("{} {}+", value, u)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub league: String,
    pub display_unit: String,
    pub scan_interval_ms: u64,
    pub follow_hz: f32,
    pub lead_ms: f64,
    pub min_match_score: f64,
    pub min_show_value: f64,
    pub min_show_unit: String,
    pub highlight_ex: f64,
    pub alert_ex: f64,
    pub alert_sound: bool,
    pub show_unpriced_badges: bool,
    pub show_hover_badges: bool,
    pub show_ground_badges: bool,
    pub stash_borders: bool, // coloured borders on valuable items in the stash/inventory
    pub price_refresh_minutes: u64,
    pub problem_reports: bool, // keep a frame when a reading looks wrong (stays on this computer)
    pub share_reports: Option<bool>, // send what was misread, without the screen (None: not asked yet)
    pub share_id: String,
    // --- loot filter written from market prices --------------------------------
    pub filter_min_value: f64,
    pub filter_min_unit: String,
    pub filter_auto: bool,   // keep an existing LootLens.filter in step with prices
    pub filter_base: String, // the filter it is built on (remembered once ours is active)
    pub window_title: String,
    pub client_log: String,
    pub require_focus: bool,
    pub exclude_from_capture: bool,
    pub masks: Vec<[f32; 4]>,
    // --- item lookup (trade) -------------------------------------------------
    pub lookup_enabled: bool,
    pub lookup_dwell_ms: u64,
    pub lookup_ilvl_window: i32,
    pub lookup_contact: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            league: "auto".into(),
            display_unit: "exalted".into(),
            scan_interval_ms: 250,
            follow_hz: 60.0,
            lead_ms: -40.0, // tags stay on their label; guessing ahead made them run off
            min_match_score: 86.0,
            min_show_value: 0.0,
            min_show_unit: "ex".into(),
            highlight_ex: 30.0,
            alert_ex: 5.0,
            alert_sound: true,
            show_unpriced_badges: false,
            show_hover_badges: true,
            show_ground_badges: true,
            stash_borders: true,
            price_refresh_minutes: 60,
            problem_reports: true,
            share_reports: None,
            share_id: String::new(),
            filter_min_value: 1.0,
            filter_min_unit: "ex".into(),
            filter_auto: true,
            filter_base: String::new(),
            window_title: "Path of Exile 2".into(),
            client_log: String::new(),
            require_focus: true,
            exclude_from_capture: true,
            masks: DEFAULT_MASKS.to_vec(),
            lookup_enabled: true,
            lookup_dwell_ms: 700,
            lookup_ilvl_window: 2,
            lookup_contact: String::new(),
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        app_dir().join("config.json")
    }

    pub fn load() -> Self {
        let p = Self::path();
        match std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<Config>(&t).ok()) {
            Some(c) => c,
            None => {
                let c = Config::default();
                c.save();
                c
            }
        }
    }

    pub fn save(&self) {
        let p = Self::path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(t) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(p, t);
        }
    }

    pub fn min_show_ex(&self, rates: &Rates) -> f64 {
        to_exalted(self.min_show_value, &self.min_show_unit, rates)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_units() {
        let r = Rates { exalted: 300.0, chaos: 25.0 };
        assert_eq!(to_exalted(1.0, "div", &r), 300.0);
        assert_eq!(to_exalted(5.0, "c", &r), 60.0);
        assert_eq!(to_exalted(7.0, "ex", &r), 7.0);
        assert_eq!(fmt_threshold(0.0, "ex"), "everything");
        assert_eq!(fmt_threshold(1.0, "div"), "1 div+");
        assert_eq!(fmt_threshold(10.0, "ex"), "10 ex+");
    }

    #[test]
    fn python_config_loads() {
        // The Python build's config.json must keep working.
        let json = r#"{"league":"auto","display_unit":"divine","masks":[[0,0.86,1,1]],"min_show_unit":"div",
                       "min_show_value":1.0,"unknown_key":5}"#;
        let c: Config = serde_json::from_str(json).unwrap();
        assert_eq!(c.display_unit, "divine");
        assert_eq!(c.masks.len(), 1);
        assert_eq!(c.scan_interval_ms, 250);
        assert_eq!(c.share_reports, None); // nobody is taken to have agreed
    }
}
