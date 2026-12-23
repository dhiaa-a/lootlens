//! Pricing the unique in front of you instead of its name.
//!
//! poe.ninja has one price per unique, but a corrupted one, one with extra sockets or one with top rolls can be worth
//! a hundred times that. poe.ninja does publish which modifiers a unique has and the range each one rolls in, so:
//!
//! 1. **Read** the modifiers of the item and find them in that list; a number outside its range was misread.
//! 2. **Search** for the same unique with the same corruption state, at least as many sockets if it has more than
//!    usual (or can't get any more), and rolls about as good.
//! 3. Loosen the rolls when hardly any are listed, and estimate from the cheapest as for rares.

use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

use crate::matcher::{normalize, ratio100};
use crate::prices::PriceBook;
use crate::smart::{GearText, Key, Target, category};
use crate::trade::{TradeData, stat_template};

/// One modifier as poe.ninja lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct SpecMod {
    pub text: String,             // plain text, ranges replaced by their lower end
    pub range: Vec<(f64, f64)>,   // per number: lowest and highest roll
    pub local: bool,              // changes the item itself: the trade site has separate stats for those
    pub optional: bool,           // not every copy has it
}

#[derive(Clone, Debug, PartialEq)]
pub struct UniqueSpec {
    pub name: String,
    pub base: String,
    pub divine: f64,
    pub listings: f64,
    pub mods: Vec<SpecMod>,
}

/// A modifier of this copy that other copies may have rolled differently.
#[derive(Clone, Debug, PartialEq)]
pub struct Roll {
    pub text: String,
    pub local: bool,
    pub optional: bool,
    pub value: Option<f64>, // average of its numbers; None if it could not be read
    pub lo: f64,
    pub hi: f64,
}

impl Roll {
    /// 0 = worst, 1 = best possible.
    pub fn score(&self) -> Option<f64> {
        self.value.filter(|_| self.hi > self.lo).map(|v| ((v - self.lo) / (self.hi - self.lo)).clamp(0.0, 1.0))
    }
    /// Nobody pays more for a higher number here.
    fn unwanted(&self) -> bool {
        let t = self.text.to_lowercase();
        ["reduced", "less ", "light radius", "attribute requirements", "damage taken", "uses remaining"].iter().any(|w| t.contains(w))
    }
}

static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([+-]?)\((-?\d+(?:\.\d+)?)-(-?\d+(?:\.\d+)?)\)|[+-]?\d+(?:\.\d+)?").unwrap());

/// "[Hazard] [Critical|Critical Hit]" -> "Hazard Critical Hit"
pub fn untag(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some((before, after)) = rest.split_once('[') {
        out += before;
        let Some((tag, tail)) = after.split_once(']') else { break };
        out += tag.rsplit('|').next().unwrap_or(tag);
        rest = tail;
    }
    out + rest
}

impl SpecMod {
    pub fn parse(m: &Value) -> Option<Self> {
        let raw = untag(m["text"].as_str()?).replace('\n', " ");
        let mut range = vec![];
        let text = NUMBER.replace_all(&raw, |c: &regex::Captures| {
            let num = |i: usize| c.get(i).and_then(|x| x.as_str().parse::<f64>().ok());
            match (num(2), num(3)) {
                (Some(a), Some(b)) => {
                    let sign = if &c[1] == "-" { -1.0 } else { 1.0 };
                    let (a, b) = (a * sign, b * sign);
                    range.push((a.min(b), a.max(b)));
                    if &c[1] == "+" && a >= 0.0 { format!("+{a}") } else { format!("{a}") }
                }
                _ => {
                    let v = c[0].trim_start_matches('+').parse().unwrap_or(0.0);
                    range.push((v, v));
                    c[0].to_string()
                }
            }
        }).to_string();
        let local = m["statIds"].as_array().into_iter().flatten().any(|s| s.as_str().is_some_and(|s| s.starts_with("local_")));
        Some(Self { text, range, local, optional: m["optional"].as_bool().unwrap_or(false) })
    }

    fn varies(&self) -> bool {
        self.optional || self.range.iter().any(|r| r.1 > r.0)
    }
}

/// Find each varying modifier of the unique among the lines of the item. A long modifier may span three lines.
fn read_rolls(spec: &UniqueSpec, lines: &[String], corrupted: bool) -> Vec<Roll> {
    let mean = |v: &[f64]| if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 };
    let candidates: Vec<(String, Vec<f64>)> = (1..=3).flat_map(|n| lines.windows(n)).map(|w| stat_template(&w.join(" "))).collect();
    let mut out = vec![];
    for m in spec.mods.iter().filter(|m| m.varies()) {
        let (norm, _) = stat_template(&m.text);
        let hit = candidates.iter().filter(|c| c.1.len() == m.range.len()).map(|c| (ratio100(&norm, &c.0), c)).filter(|c| c.0 >= 90.0)
            .max_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        if hit.is_none() && m.optional {
            continue; // this copy does not have it
        }
        // a corruption can push a roll past its normal range
        let fits = |v: f64, r: (f64, f64)| {
            let slack = if corrupted { 0.25 * r.0.abs().max(r.1.abs()) } else { 0.0 } + 1e-6;
            v >= r.0 - slack && v <= r.1 + slack
        };
        let value = hit.filter(|(_, c)| c.1.iter().zip(&m.range).all(|(v, r)| fits(*v, *r))).map(|(_, c)| mean(&c.1));
        out.push(Roll {
            text: m.text.clone(), local: m.local, optional: m.optional, value,
            lo: mean(&m.range.iter().map(|r| r.0).collect::<Vec<_>>()), hi: mean(&m.range.iter().map(|r| r.1).collect::<Vec<_>>()),
        });
    }
    out
}

/// Recognise the unique and its rolls. False if it is unidentified or unknown.
pub fn identify(g: &mut GearText, prices: &PriceBook) -> bool {
    if g.rarity != "Unique" || g.name.is_empty() || normalize(&g.name) == normalize(&g.base) || g.mods.iter().any(|m| m.eq_ignore_ascii_case("unidentified")) {
        return false;
    }
    let Some(spec) = prices.unique(&g.name, &g.base) else { return false };
    g.rolls = read_rolls(&spec, &g.mods, g.corrupted);
    g.name = spec.name;
    true
}

/// `unique|Quilted Vest|82|foxshade|c|110,27`
pub fn key(g: &GearText) -> String {
    let rolls: Vec<String> = g.rolls.iter().map(|r| r.value.map_or("?".into(), |v| format!("{v}"))).collect();
    format!("unique|{}|{}|{}|{}|{}", g.base, g.ilvl.unwrap_or(0), normalize(&g.name), if g.corrupted { "c" } else { "-" }, rolls.join(","))
}

/// The same copy, allowing for an item level that was not shown, unread rolls and (out of three or more) one misread roll?
pub fn same(a: &str, b: &str) -> bool {
    let (a, b): (Vec<&str>, Vec<&str>) = (a.split('|').collect(), b.split('|').collect());
    if a.len() != 6 || b.len() != 6 || a[0] != b[0] || a[1] != b[1] || a[3] != b[3] || a[4] != b[4] || (a[2] != b[2] && a[2] != "0" && b[2] != "0") {
        return false;
    }
    let (x, y): (Vec<&str>, Vec<&str>) = (a[5].split(',').collect(), b[5].split(',').collect());
    let off = x.iter().zip(&y).filter(|(p, q)| p != q && **p != "?" && **q != "?").count();
    x.len() == y.len() && off <= (x.len() >= 3) as usize
}

/// The same copy with exactly the same rolls read (the item level does not matter for the price).
pub fn same_rolls(a: &str, b: &str) -> bool {
    let f = |k: &str| k.split('|').enumerate().filter(|(i, _)| *i != 2).map(|p| p.1.to_string()).collect::<Vec<_>>();
    a.starts_with("unique|") && !a.contains('?') && f(a) == f(b)
}

/// "Foxshade · corrupted · rolls 72%"
pub fn title(g: &GearText) -> String {
    let s: Vec<f64> = g.rolls.iter().filter(|r| !r.unwanted()).filter_map(Roll::score).collect();
    let mut t = g.name.clone();
    if g.corrupted {
        t += " · corrupted";
    }
    if !s.is_empty() {
        t += &format!(" · rolls {:.0}%", 100.0 * s.iter().sum::<f64>() / s.len() as f64);
    }
    t
}

/// What poe.ninja says for any copy.
pub fn usual_ex(g: &GearText, prices: &PriceBook) -> Option<f64> {
    if g.rarity != "Unique" {
        return None;
    }
    prices.unique(&g.name, &g.base).map(|u| prices.to_exalted(u.divine))
}

/// Below this (in exalted orbs) a unique has to be special to be worth a search.
const CHEAP_EX: f64 = 5.0;

/// A cheap unique that is no better than the others: its usual price is all there is to say.
pub fn ordinary(g: &GearText, usual_ex: Option<f64>) -> bool {
    let rolls: Option<Vec<f64>> = g.rolls.iter().filter(|r| r.hi > r.lo && !r.unwanted()).map(Roll::score).collect(); // None: some are unread
    g.rarity == "Unique" && usual_ex.is_some_and(|u| u < CHEAP_EX) && !g.corrupted && g.enchants.is_empty() && wanted_sockets(g).is_none() && !g.rolls.iter().any(|r| r.optional)
        && rolls.is_some_and(|s| s.iter().sum::<f64>() <= 0.75 * s.len() as f64 && s.iter().all(|x| *x < 0.95))
}

/// How many sockets anyone can put on an item of this class.
fn usual_sockets(class: &str) -> u32 {
    match category(class) {
        Some("armour.chest" | "weapon.twomace" | "weapon.twoaxe" | "weapon.twosword" | "weapon.staff" | "weapon.warstaff" | "weapon.bow" | "weapon.crossbow") => 2,
        _ => 1,
    }
}

/// Sockets a comparable copy must have: more than usual, or on a corrupted item, which can't get any more.
fn wanted_sockets(g: &GearText) -> Option<u32> {
    g.sockets.filter(|&n| n > usual_sockets(&g.class) || (g.corrupted && n > 0))
}

/// What every comparable copy has, for the card.
pub fn fixed(g: &GearText) -> Vec<String> {
    let mut v = vec![if g.corrupted { "corrupted" } else { "not corrupted" }.to_string()];
    v.extend(wanted_sockets(g).map(|n| format!("{n} socket{}", if n == 1 { "" } else { "s" })));
    v
}

/// The rolls worth asking for, best first. `value` is the lowest one that is still comparable.
pub fn keys(g: &GearText, data: &TradeData) -> Vec<Key> {
    let mut v: Vec<(f64, Key)> = g.rolls.iter().filter(|r| r.optional || !r.unwanted()).filter_map(|r| {
        let value = r.value?;
        let score = if r.optional { 1.0 } else { r.score()? };
        if score < 0.3 {
            return None; // any copy will do
        }
        let id = data.stat_id(&r.text, r.local)?;
        let min = ((value - 0.15 * (r.hi - r.lo)) * 10.0).floor() / 10.0;
        let shown = if r.hi > r.lo { format!("{} ({:.0}%)", with_value(&r.text, value), score * 100.0) } else { r.text.clone() };
        Some((score, Key { label: shown, target: Target::Stat(id), value: min, must: false }))
    }).collect();
    // a corruption bonus is printed like any other line in the tooltip; only the copied text marks it
    v.extend(g.enchants.iter().filter_map(|e| {
        let (id, nums) = data.enchant(e)?;
        let value = if nums.is_empty() { 0.0 } else { nums.iter().sum::<f64>() / nums.len() as f64 };
        Some((2.0, Key { label: e.clone(), target: Target::Stat(id), value: (value * 0.8).floor(), must: false }))
    }));
    v.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
    v.truncate(6); // the site refuses long searches
    v.into_iter().map(|k| k.1).collect()
}

/// A single number is shown as rolled; "Adds 5 to 10" as the average, which is what the site compares.
fn with_value(text: &str, v: f64) -> String {
    let n = NUMBER.find_iter(text).count();
    let shown = (v * 10.0).round() / 10.0;
    if n == 1 { NUMBER.replace(text, |c: &regex::Captures| format!("{}{shown}", if c[0].starts_with('+') { "+" } else { "" })).to_string() } else { format!("{text}, average {shown}") }
}

/// Trade query: this unique, same corruption state and sockets, at least `need` of the rolls.
pub fn body(g: &GearText, keys: &[Key], need: usize) -> Value {
    let filters: Vec<Value> = keys.iter().filter_map(|k| match &k.target {
        Target::Stat(id) if k.value != 0.0 => Some(json!({"id": id, "value": {"min": k.value}})),
        Target::Stat(id) => Some(json!({"id": id})),
        Target::Property(_) => None,
    }).collect();
    let stats = if need == 0 || filters.is_empty() { json!([]) } else { json!([{"type": "count", "value": {"min": need}, "filters": filters}]) };
    let mut f = json!({
        "type_filters": {"filters": {"rarity": {"option": "unique"}}},
        "misc_filters": {"filters": {"corrupted": {"option": if g.corrupted { "true" } else { "false" }}, "identified": {"option": "true"}}},
    });
    if let Some(n) = wanted_sockets(g) {
        f["equipment_filters"] = json!({"filters": {"rune_sockets": {"min": n}}});
    }
    json!({"query": {"status": {"option": "available"}, "name": g.name, "type": g.base, "stats": stats, "filters": f}, "sort": {"price": "asc"}})
}

/// What the estimate could not take into account.
pub fn cautions(g: &GearText) -> Vec<String> {
    let socketable = category(&g.class).is_some_and(|c| (c.starts_with("armour.") && c != "armour.quiver") || c.starts_with("weapon."));
    let mut v = vec![];
    if g.sockets.is_none() && g.corrupted && socketable {
        v.push("sockets not counted: press Ctrl+C on the item".to_string());
    }
    let unread = g.rolls.iter().filter(|r| r.value.is_none() && !r.unwanted()).count();
    if unread > 0 {
        v.push(format!("{unread} roll{} not readable", if unread == 1 { "" } else { "s" }));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> UniqueSpec {
        let m = |t: &str, ids: Value| SpecMod::parse(&json!({"text": t, "statIds": ids})).unwrap();
        UniqueSpec {
            name: "Foxshade".into(), base: "Quilted Vest".into(), divine: 0.003, listings: 6801.0,
            mods: vec![m("+(80-120) to [Evasion] Rating", json!(["local_base_evasion_rating"])), m("+(20-30) to [Dexterity|Dexterity]", json!([])),
                       m("20% increased Movement Speed when on Full Life", json!([])), m("Adds (8-12) to (16-20) [Cold|Cold] Damage", json!([]))],
        }
    }

    fn data() -> TradeData {
        TradeData::from_json(&json!({"result": []}), &json!({"result": [
            {"id": "explicit", "entries": [{"id": "e.ev", "text": "# to Evasion Rating"}, {"id": "e.evl", "text": "# to Evasion Rating (Local)"}, {"id": "e.dex", "text": "# to Dexterity"}]},
            {"id": "enchant", "entries": [{"id": "x.fire", "text": "#% to Fire Resistance"}]}]}))
    }

    fn gear(mods: &[&str], corrupted: bool, sockets: Option<u32>) -> GearText {
        let mods: Vec<String> = mods.iter().map(|s| s.to_string()).collect();
        let rolls = read_rolls(&spec(), &mods, corrupted);
        GearText { class: "Body Armours".into(), name: "Foxshade".into(), base: "Quilted Vest".into(), rarity: "Unique".into(), ilvl: Some(82), corrupted, sockets, mods, rolls, ..Default::default() }
    }

    #[test]
    fn ranges_are_parsed_with_their_signs() {
        let p = |t: &str| SpecMod::parse(&json!({"text": t})).unwrap();
        assert_eq!(p("-(20-5)% to all [ElementalDamage|Elemental] [Resistances]").range, vec![(-20.0, -5.0)]);
        assert_eq!(p("+(-1-1) to Maximum [Charges|Power Charges]").range, vec![(-1.0, 1.0)]);
        assert_eq!(p("(101-150)% increased [Armour|Armour]").text, "101% increased Armour");
        assert!(!p("50% increased Mana").varies());
    }

    #[test]
    fn rolls_are_found_across_lines_and_misreadings_rejected() {
        let g = gear(&["+110 to evasion rating", "+271 to dexterity", "adds 10 to 18", "cold damage"], false, None);
        assert_eq!(g.rolls.iter().map(|r| r.value).collect::<Vec<_>>(), vec![Some(110.0), None, Some(14.0)]);
        assert_eq!(g.rolls[0].score(), Some(0.75));
        assert_eq!(gear(&["+30 to dexterity", "+130 to evasion rating"], true, None).rolls[0].value, Some(130.0)); // corruption
        assert_eq!(gear(&["+130 to evasion rating"], false, None).rolls[0].value, None);
        assert_eq!(cautions(&gear(&["+110 to evasion rating", "+27 to dexterity", "adds 10 to 18 cold damage"], false, None)), Vec::<String>::new());
    }

    #[test]
    fn the_search_names_the_version() {
        let mut g = gear(&["+110 to evasion rating", "+21 to dexterity"], true, Some(4));
        g.enchants = vec!["+15% to Fire Resistance".into()];
        let k = keys(&g, &data());
        // the local stat, not the global one; the bad dexterity roll is not asked for; the corruption bonus is
        assert_eq!(k.iter().map(|k| (k.target.clone(), k.value)).collect::<Vec<_>>(), vec![(Target::Stat("x.fire".into()), 12.0), (Target::Stat("e.evl".into()), 104.0)]);
        let b = body(&g, &k, 2);
        let f = &b["query"]["filters"];
        assert_eq!((b["query"]["name"].as_str(), b["query"]["type"].as_str()), (Some("Foxshade"), Some("Quilted Vest")));
        assert_eq!((&f["misc_filters"]["filters"]["corrupted"]["option"], &f["equipment_filters"]["filters"]["rune_sockets"]["min"]), (&json!("true"), &json!(4)));
        assert_eq!(b["query"]["stats"][0]["value"]["min"], 2);
        assert_eq!(body(&g, &k, 0)["query"]["stats"], json!([]));
        // two sockets on an uncorrupted body armour are nothing special
        let plain = gear(&["+110 to evasion rating"], false, Some(2));
        assert!(body(&plain, &[], 0)["query"]["filters"].get("equipment_filters").is_none());
        assert_eq!(title(&g), "Foxshade · corrupted · rolls 42%");
        assert!(cautions(&gear(&["+110 to evasion rating"], true, None))[0].contains("Ctrl+C"));
    }

    #[test]
    fn only_special_copies_of_a_cheap_unique_are_searched() {
        let plain = gear(&["+95 to Evasion Rating", "+24 to Dexterity", "Adds 9 to 17 Cold Damage"], false, None);
        assert!(ordinary(&plain, Some(1.0)));
        assert!(!ordinary(&plain, Some(40.0)) && !ordinary(&plain, None));
        assert!(!ordinary(&gear(&["+95 to Evasion Rating", "+24 to Dexterity", "Adds 9 to 17 Cold Damage"], true, None), Some(1.0))); // corrupted
        assert!(!ordinary(&gear(&["+95 to Evasion Rating", "+30 to Dexterity", "Adds 9 to 17 Cold Damage"], false, None), Some(1.0))); // a perfect roll
        assert!(!ordinary(&gear(&["+95 to Evasion Rating", "Adds 9 to 17 Cold Damage"], false, None), Some(1.0))); // one was not read
        assert!(!ordinary(&gear(&["+95 to Evasion Rating", "+24 to Dexterity", "Adds 9 to 17 Cold Damage"], false, Some(3)), Some(1.0))); // extra sockets
    }

    #[test]
    fn copies_are_told_apart() {
        let k = |m: &[&str], c: bool, lvl: i32| { let mut g = gear(m, c, None); g.ilvl = Some(lvl).filter(|l| *l > 0); key(&g) };
        let a = k(&["+110 to evasion rating", "+27 to dexterity", "adds 10 to 18 cold damage"], false, 82);
        assert!(same(&a, &k(&["+110 to evasion rating", "+27 to dexterity", "adds 10 to 18 cold damage"], false, 0)));
        assert!(same(&a, &k(&["+116 to evasion rating", "+27 to dexterity"], false, 82))); // one misread, one unread
        assert!(!same(&a, &k(&["+90 to evasion rating", "+22 to dexterity", "adds 10 to 18 cold damage"], false, 82)));
        assert!(!same(&a, &k(&["+110 to evasion rating", "+27 to dexterity", "adds 10 to 18 cold damage"], true, 82)));
    }

    #[test]
    fn a_second_copy_reuses_the_answer_only_for_the_same_rolls() {
        assert!(same_rolls("unique|Arced Blade|81|hiltless|-|107,8", "unique|Arced Blade|0|hiltless|-|107,8"));
        assert!(!same_rolls("unique|Arced Blade|81|hiltless|-|107,8", "unique|Arced Blade|0|hiltless|-|107,9"));
        assert!(!same_rolls("unique|Arced Blade|81|hiltless|-|107,?", "unique|Arced Blade|0|hiltless|-|107,?"));
    }
}
