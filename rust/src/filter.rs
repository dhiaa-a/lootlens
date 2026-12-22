//! Loot filter driven by market prices.
//!
//! LootLens never edits your own filter. It writes a separate `LootLens.filter`: your current filter
//! (the "base", e.g. NeverSink) with a block of price rules in front. The game uses the first block that
//! matches, so the price rules win and everything they do not mention behaves as before.
//!
//! Rules, from the poe.ninja price of each stackable item:
//! - shown and coloured by what the *stack* is worth (`StackSize >= n`), in four tiers;
//! - hidden when the stack is worth less than your minimum;
//! - items that trade too little for a trustworthy price are left to the base filter, never hidden;
//! - uniques are highlighted only when even the cheapest unique of that base is worth a divine.
//!
//! The game refuses a filter that names an unknown base type, so only names the base filter itself
//! uses are written. The game has to be told to reload the filter (Options -> Game), which is up to you.

use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::prices::{PKind, PriceBook, PriceEntry};
use crate::valuation::THIN_EXCHANGE_DIV;

pub const FILE: &str = "LootLens.filter";
const BEGIN: &str = "#=== LootLens price rules: begin ===";
const END: &str = "#=== LootLens price rules: end ===";
/// An orb quoted at 0.9999 ex must not fall under a minimum of 1 ex.
const SLACK: f64 = 0.97;
/// Stack sizes used in rules (each item's needed stack is rounded up to one of these).
const STEPS: &[u32] = &[1, 2, 3, 4, 5, 6, 8, 10, 15, 20, 30, 50, 100, 200, 500];

struct Tier {
    name: &'static str,
    min_ex: f64,
    style: &'static str,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// Item types per tier, best first (counted by the value of a single one).
    pub tiers: Vec<(String, usize)>,
    pub hidden: Vec<String>,
    pub thin: usize,
    pub uniques: usize,
    pub base: String,
    pub changed: bool,
}

fn tiers(div_ex: f64, highlight_ex: f64, min_ex: f64) -> Vec<Tier> {
    let mut v = vec![
        Tier { name: "5 div and up", min_ex: 5.0 * div_ex, style: "SetFontSize 45\nSetTextColor 255 0 0 255\nSetBorderColor 255 0 0 255\nSetBackgroundColor 255 255 255 255\nPlayAlertSound 6 300\nPlayEffect Red\nMinimapIcon 0 Red Star" },
        Tier { name: "1 div and up", min_ex: div_ex, style: "SetFontSize 45\nSetTextColor 255 255 255 255\nSetBorderColor 255 255 255 255\nSetBackgroundColor 245 105 90 255\nPlayAlertSound 1 300\nPlayEffect Red\nMinimapIcon 0 Red Circle" },
        Tier { name: "valuable", min_ex: highlight_ex, style: "SetFontSize 43\nSetTextColor 0 0 0 255\nSetBorderColor 0 0 0 255\nSetBackgroundColor 245 105 90 255\nPlayAlertSound 2 300\nPlayEffect Yellow\nMinimapIcon 1 Yellow Circle" },
        Tier { name: "worth picking up", min_ex, style: "SetFontSize 40\nSetTextColor 0 0 0 255\nSetBorderColor 0 0 0 255\nSetBackgroundColor 240 180 100 255\nPlayEffect White\nMinimapIcon 2 White Circle" },
    ];
    // a minimum above a tier swallows that tier
    v.retain(|t| t.min_ex >= min_ex);
    v
}

/// Every item name the filter's `BaseType` lines use.
fn known_bases(filter: &str) -> HashSet<String> {
    filter.lines().map(|l| l.trim_start_matches(['#', ' ', '\t'])).filter(|l| l.starts_with("BaseType"))
        .flat_map(|l| l.split('"').skip(1).step_by(2)).map(str::to_string).collect()
}

fn quoted(names: &[&str]) -> String {
    names.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(" ")
}

fn block(show: bool, note: &str, conditions: &[String], style: &str) -> String {
    let mut s = format!("{} # LootLens: {note}\n", if show { "Show" } else { "Hide" });
    for l in conditions.iter().map(String::as_str).chain(style.lines()) {
        s += &format!("\t{l}\n");
    }
    s + "\n"
}

/// The price rules for the given prices. `min_ex` is the least a drop must be worth to be shown.
pub fn rules(entries: &[PriceEntry], div_ex: f64, highlight_ex: f64, min_ex: f64, known: &HashSet<String>) -> (String, Report) {
    let mut rep = Report::default();
    let mut out = String::new();
    let mut items: Vec<(&str, f64)> = Vec::new();
    for e in entries.iter().filter(|e| e.kind == PKind::Currency && known.contains(&e.name)) {
        if e.volume < THIN_EXCHANGE_DIV || e.divine <= 0.0 { rep.thin += 1 } else { items.push((&e.name, e.divine * div_ex)) }
    }
    items.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap().then(a.0.cmp(b.0)));

    let tiers = tiers(div_ex, highlight_ex, min_ex.max(1e-6));
    // uniques whose every candidate is worth a divine or more
    let mut uniques: Vec<&str> = entries.iter()
        .filter(|e| e.kind == PKind::UniqueBase && e.volume >= 5.0 && known.contains(&e.name))
        .filter(|e| !e.candidates.is_empty() && e.candidates.iter().all(|c| c.1 >= 1.0)).map(|e| e.name.as_str()).collect();
    uniques.sort();
    rep.uniques = uniques.len();
    if !uniques.is_empty() {
        out += &block(true, "uniques of these bases are all worth 1 div or more", &["Rarity Unique".into(), format!("BaseType == {}", quoted(&uniques))],
                      "SetFontSize 45\nSetTextColor 255 255 255 255\nSetBorderColor 255 255 255 255\nSetBackgroundColor 188 96 37 255\nPlayAlertSound 6 300\nPlayEffect Red\nMinimapIcon 0 Yellow Star");
    }
    for t in &tiers {
        let mut by_stack: BTreeMap<u32, Vec<&str>> = BTreeMap::new();
        for (n, ex) in &items {
            let need = (t.min_ex * SLACK / ex).ceil().max(1.0);
            if let Some(&s) = STEPS.iter().find(|&&s| s as f64 >= need) {
                by_stack.entry(s).or_default().push(n);
            }
        }
        rep.tiers.push((t.name.to_string(), by_stack.get(&1).map_or(0, |v| v.len())));
        for (s, names) in &by_stack {
            let mut cond = vec![format!("BaseType == {}", quoted(names))];
            if *s > 1 {
                cond.push(format!("StackSize >= {s}"));
            }
            out += &block(true, &format!("{} (stack of {s}+)", t.name), &cond, t.style);
        }
    }
    let low: Vec<&str> = items.iter().filter(|i| i.1 < min_ex * SLACK).map(|i| i.0).collect();
    if !low.is_empty() {
        out += &block(false, "stack worth less than your minimum", &[format!("BaseType == {}", quoted(&low))], "SetFontSize 18\nSetBackgroundColor 20 20 0 0");
    }
    // tiers are cumulative ("1 div and up" contains "5 div and up"): report each item once
    for i in (1..rep.tiers.len()).rev() {
        rep.tiers[i].1 -= rep.tiers[i - 1].1;
    }
    rep.hidden = low.iter().map(|s| s.to_string()).collect();
    (out, rep)
}

/// The base filter with the price rules in front (any earlier LootLens block is replaced).
pub fn compose(base: &str, rules: &str) -> String {
    let base = match (base.find(BEGIN), base.find(END)) {
        (Some(a), Some(b)) if b > a => format!("{}{}", &base[..a], base[b + END.len()..].trim_start()),
        _ => base.to_string(),
    };
    // metadata the game puts on top of downloaded filters would mislabel ours
    let body: Vec<&str> = base.lines().skip_while(|l| {
        l.starts_with("#Online Item Filter") || ["#name:", "#version:", "#realm:", "#errors:", "#hash:", "#filterVersion:", "#filterType:", "#lastUpdate:", "#monthTimeStamp:"].iter().any(|k| l.starts_with(k))
    }).collect();
    format!("{BEGIN}\n# Written by LootLens from live prices. Edits in this section are overwritten.\n\n{rules}{END}\n\n{}\n", body.join("\n").trim_end())
}

// ------------------------------------------------------------------------------------ files

pub fn game_dir() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("USERPROFILE")?);
    ["Documents", "OneDrive/Documents"].iter().map(|d| home.join(d).join("My Games").join("Path of Exile 2")).find(|p| p.is_dir())
}

/// The filter the game is set to use, from its own settings file.
fn active_filter(dir: &Path) -> Option<String> {
    let ini = std::fs::read(dir.join("poe2_production_Config.ini")).ok()?;
    String::from_utf8_lossy(&ini).lines().find_map(|l| l.strip_prefix("item_filter=").map(|v| v.trim().to_string())).filter(|v| !v.is_empty())
}

/// Path of a filter by the name the game uses: a file in the folder, or a followed online filter.
fn locate(dir: &Path, name: &str) -> Option<PathBuf> {
    [dir.join(name), dir.join(format!("{name}.filter")), dir.join("OnlineFilters").join(name)].into_iter().find(|p| p.is_file())
}

/// Which filter to build on: the active one, or the remembered one once LootLens' own is active.
pub fn base_name(dir: &Path, remembered: &str) -> Option<String> {
    match active_filter(dir) {
        Some(a) if !a.eq_ignore_ascii_case(FILE) && !a.eq_ignore_ascii_case("LootLens") => Some(a),
        _ => (!remembered.is_empty()).then(|| remembered.to_string()),
    }
}

/// Friendly name of a filter ("Endgame Mapping" instead of "vpoRlpHJ").
pub fn title(dir: &Path, name: &str) -> String {
    locate(dir, name).and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| t.lines().take(12).find_map(|l| l.strip_prefix("#name:").map(|n| n.trim().to_string()))).unwrap_or_else(|| name.to_string())
}

/// Build `LootLens.filter` next to the game's other filters. Returns what it contains.
pub fn write(dir: &Path, out: &Path, base: &str, prices: &PriceBook, highlight_ex: f64, min_ex: f64) -> Result<Report> {
    let path = locate(dir, base).with_context(|| format!("base filter \"{base}\" not found"))?;
    let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let known = known_bases(&text);
    let entries = prices.snapshot();
    let div_ex = prices.rates().exalted;
    if entries.is_empty() || div_ex <= 0.0 {
        bail!("no prices loaded yet");
    }
    if known.is_empty() {
        bail!("base filter \"{base}\" names no items");
    }
    let (rules, mut rep) = rules(&entries, div_ex, highlight_ex, min_ex, &known);
    let new = compose(&text, &rules);
    rep.base = title(dir, base);
    rep.changed = std::fs::read_to_string(out).map_or(true, |old| old != new);
    if rep.changed {
        let tmp = out.with_extension("filter.tmp");
        std::fs::write(&tmp, new)?;
        std::fs::rename(&tmp, out)?;
    }
    Ok(rep)
}

/// Write the filter for the app: remembers the base filter and the last report. `create` = the user asked;
/// otherwise only an existing `LootLens.filter` is kept up to date.
pub fn update(sh: &crate::shared::Shared, create: bool) -> Result<Report> {
    let dir = game_dir().context("PoE2 settings folder not found")?;
    let out = dir.join(FILE);
    if !create && !out.is_file() {
        bail!("no {FILE} yet");
    }
    let c = sh.cfg.read().clone();
    let base = base_name(&dir, &c.filter_base).context("no filter is selected in the game: choose one there first")?;
    let rates = sh.prices.rates();
    let min_ex = crate::config::to_exalted(c.filter_min_value, &c.filter_min_unit, &rates);
    let rep = write(&dir, &out, &base, &sh.prices, c.highlight_ex, min_ex)?;
    if c.filter_base != base {
        sh.cfg.write().filter_base = base;
        sh.save_cfg();
    }
    log::info!("filter: {:?} from \"{}\", {} hidden, changed: {}", rep.tiers, rep.base, rep.hidden.len(), rep.changed);
    *sh.filter.lock() = Some(rep.clone());
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cur(name: &str, divine: f64, volume: f64) -> PriceEntry {
        PriceEntry { name: name.into(), divine, volume, kind: PKind::Currency, ..Default::default() }
    }

    const BASE: &str = "#Online Item Filter\n#name:Mine\n#hash:abc\n# NeverSink\nShow\n\tBaseType == \"Chaos Orb\" \"Exalted Orb\" \"Divine Orb\" \"Regal Orb\" \"Mirror of Kalandra\" \"Odd Thing\" \"Silk Robe\" \"Ring\"\n\nHide\n";

    /// What the game would do: first block whose conditions all match.
    fn verdict(filter: &str, name: &str, stack: u32, unique: bool) -> Option<(bool, String)> {
        for b in filter.split("\n\n") {
            let mut ls = b.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
            let Some(head) = ls.next() else { continue };
            assert!(head.starts_with("Show") || head.starts_with("Hide"), "stray line {head:?}");
            let ok = ls.clone().all(|l| {
                if let Some(v) = l.strip_prefix("BaseType == ") { v.split('"').any(|n| n == name) }
                else if let Some(v) = l.strip_prefix("StackSize >= ") { stack >= v.parse::<u32>().unwrap() }
                else if l == "Rarity Unique" { unique } else { true }
            });
            if ok {
                return Some((head.starts_with("Show"), head.to_string()));
            }
        }
        None
    }

    fn sample(min_ex: f64) -> (String, Report) {
        let mut entries = vec![cur("Mirror of Kalandra", 1800.0, 500.0), cur("Divine Orb", 1.0, 9999.0), cur("Chaos Orb", 0.036, 9000.0), cur("Exalted Orb", 0.99989 / 300.0, 9000.0),
                               cur("Regal Orb", 0.0027, 800.0), cur("Odd Thing", 0.0001, 0.5), cur("Not In Filter", 0.5, 900.0)];
        for (n, lo) in [("Silk Robe", 2.0), ("Ring", 0.01)] {
            entries.push(PriceEntry { name: n.into(), divine: 50.0, volume: 40.0, kind: PKind::UniqueBase, candidates: vec![("A".into(), 50.0), ("B".into(), lo)], ..Default::default() });
        }
        let (r, rep) = rules(&entries, 300.0, 30.0, min_ex, &known_bases(BASE));
        (compose(BASE, &r), rep)
    }

    #[test]
    fn drops_are_ranked_by_what_the_stack_is_worth() {
        let (f, rep) = sample(1.0);
        let v = |n: &str, s| verdict(&f, n, s, false).unwrap();
        assert!(v("Mirror of Kalandra", 1).1.contains("5 div and up"));
        assert!(v("Divine Orb", 1).1.contains("1 div and up") && v("Divine Orb", 5).1.contains("5 div and up"));
        assert!(v("Chaos Orb", 1).1.contains("worth picking up"), "{:?}", v("Chaos Orb", 1)); // 10.8 ex
        assert!(v("Chaos Orb", 3).1.contains("valuable")); // 32 ex
        assert!(v("Exalted Orb", 1).0, "0.9999 ex counts as 1 ex");
        assert!(!v("Regal Orb", 1).0 && v("Regal Orb", 2).0); // 0.8 ex each: hidden alone, shown as a pair
        assert_eq!(v("Odd Thing", 1).1, "Show"); // hardly traded: the base filter decides
        assert!(!f.contains("Not In Filter")); // unknown to the base filter: the game might reject it
        assert_eq!((rep.hidden.clone(), rep.thin), (vec!["Regal Orb".to_string()], 1));
        assert_eq!(rep.tiers.iter().map(|t| t.1).collect::<Vec<_>>(), [1, 1, 0, 2]);
    }

    #[test]
    fn uniques_are_only_promoted_when_every_candidate_is_valuable() {
        let (f, rep) = sample(1.0);
        assert!(verdict(&f, "Silk Robe", 1, true).unwrap().1.contains("uniques"));
        assert_eq!(verdict(&f, "Ring", 1, true).unwrap().1, "Show"); // could be the cheap one: base filter
        assert_eq!(verdict(&f, "Silk Robe", 1, false).unwrap().1, "Show"); // a white one is untouched
        assert_eq!(rep.uniques, 1);
    }

    #[test]
    fn a_high_minimum_hides_more_and_never_shows_less_than_it() {
        let (f, _) = sample(300.0);
        assert!(!verdict(&f, "Chaos Orb", 10, false).unwrap().0 && verdict(&f, "Chaos Orb", 30, false).unwrap().0);
        assert!(verdict(&f, "Divine Orb", 1, false).unwrap().0);
    }

    #[test]
    fn rebuilding_on_its_own_output_replaces_the_rules() {
        let (f, _) = sample(1.0);
        assert!(!f.contains("#name:") && f.contains("# NeverSink"));
        let again = compose(&f, "Show # new\n\n");
        assert_eq!(again.matches(BEGIN).count(), 1);
        assert!(!again.contains("5 div and up") && again.contains("# NeverSink"));
    }
}
