//! Smart pricing for rare items: decide what matters on the item, find comparable listings, estimate.
//!
//! On the trade site you would tick the good modifiers, lower the minimums a bit and loosen the search until
//! something shows up. This does the same automatically:
//!
//! 1. **Read** the item (its Ctrl+C text, or the hovered tooltip) into trade-site stats.
//! 2. **Reduce** it to what buyers search for: resistances are added up, life/attributes become totals,
//!    armour and weapons are judged by their defences / damage per second, filler modifiers are dropped.
//! 3. **Search** the whole item class for rares that are about as good on all of these, then on all but one,
//!    and so on, until there are enough comparable listings.
//! 4. **Estimate** from the cheapest comparables, one per seller, without obvious bait prices.
//!
//! The result is an asking-price estimate: nobody publishes PoE2 sales of rare items.

use serde_json::{Value, json};

use crate::trade::TradeData;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Stat(String),           // trade stat id
    Property(&'static str), // equipment filter: es, ev, ar, pdps, dps
}

/// One thing the search compares, e.g. "elemental resistance 85".
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub label: String,
    pub target: Target,
    pub value: f64,
    pub must: bool, // price driver that a comparable item needs to have
}

/// An item reduced to its class, properties and modifiers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GearText {
    pub class: String,
    pub name: String,
    pub base: String,
    pub rarity: String,
    pub ilvl: Option<i32>,
    pub corrupted: bool,
    pub quality: f64,
    pub props: Vec<(String, String)>, // "Energy Shield" -> "250"
    pub mods: Vec<String>,            // one line each, annotations removed
    pub sockets: Option<u32>,         // only the copied text tells
    pub enchants: Vec<String>,        // corruption bonuses, as marked in the copied text
    pub rolls: Vec<crate::uniques::Roll>, // uniques: see `uniques::identify`
}

impl GearText {
    /// Identifies the item without its modifiers, so a misread digit does not start a new search.
    pub fn key(&self) -> String {
        if self.rarity == "Unique" {
            return crate::uniques::key(self);
        }
        format!("rare|{}|{}|{}", self.base, self.ilvl.unwrap_or(0), crate::matcher::normalize(&self.name))
    }

    /// Is `key` the same item, allowing for a slightly different reading of its name?
    pub fn same_as(&self, key: &str) -> bool {
        let own = self.key();
        if self.rarity == "Unique" {
            return crate::uniques::same(&own, key);
        }
        let (a, b): (Vec<&str>, Vec<&str>) = (own.split('|').collect(), key.split('|').collect());
        if a.len() != 4 || b.len() != 4 || a[..2] != b[..2] {
            return false;
        }
        // the item level is 0 when the tooltip did not show it
        (a[2] == b[2] || a[2] == "0" || b[2] == "0") && !a[3].is_empty() && !b[3].is_empty() && crate::matcher::ratio100(a[3], b[3]) >= 80.0
    }

    pub fn title(&self) -> String {
        if self.rarity == "Unique" {
            return crate::uniques::title(self);
        }
        format!("{}{} · rare", self.base, self.ilvl.map(|i| format!(" · ilvl {i}")).unwrap_or_default())
    }
}

/// Parse the text PoE2 puts on the clipboard for a piece of gear (plain or advanced copy).
pub fn parse_gear(text: &str) -> Option<GearText> {
    let mut g = GearText::default();
    let mut sections: Vec<Vec<&str>> = vec![vec![]];
    for l in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if l.starts_with("--------") {
            sections.push(vec![]);
        } else {
            sections.last_mut().unwrap().push(l);
        }
    }
    let head = &sections[0];
    g.class = head.first()?.strip_prefix("Item Class:")?.trim().to_string();
    g.rarity = head.get(1)?.strip_prefix("Rarity:")?.trim().to_string();
    g.name = head.get(2)?.to_string();
    g.base = head.get(3).or(head.get(2))?.to_string();
    let ilvl_at = sections.iter().position(|s| s.iter().any(|l| l.starts_with("Item Level:")))?;
    for l in sections[1..ilvl_at].iter().flatten() {
        if let Some((k, v)) = l.split_once(':') {
            let v = v.replace("(augmented)", "").trim().to_string();
            if k.starts_with("Quality") {
                g.quality = first_num(&v).unwrap_or(0.0);
            } else {
                g.props.push((k.trim().to_string(), v));
            }
        }
    }
    g.sockets = Some(g.props.iter().find(|p| p.0 == "Sockets").map_or(0, |p| p.1.matches('S').count() as u32));
    g.ilvl = sections[ilvl_at].iter().find_map(|l| l.strip_prefix("Item Level:")).and_then(|v| v.trim().parse().ok());
    for l in sections[ilvl_at + 1..].iter().flatten() {
        if matches!(*l, "Corrupted" | "Twice Corrupted") {
            g.corrupted = true;
        }
        // rune bonuses come with whatever is socketed, not with the item
        if l.starts_with('{') || l.starts_with("Note:") || l.ends_with("(rune)") {
            continue;
        }
        if l.ends_with("(enchant)") {
            g.enchants.push(clean_mod(l));
        }
        g.mods.push(clean_mod(l));
    }
    Some(g)
}

/// "+139(120-139) to maximum Life (fractured)" -> "+139 to maximum Life"
pub fn clean_mod(l: &str) -> String {
    let mut out = String::new();
    let mut rest = l;
    while let Some(a) = rest.find('(') {
        let Some(b) = rest[a..].find(')').map(|b| a + b) else { break };
        let inner = &rest[a + 1..b];
        let annotation = matches!(inner, "implicit" | "fractured" | "crafted" | "desecrated" | "enchant" | "augmented" | "rune")
            || (inner.contains('-') && inner.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | '.' | '+')));
        out += &rest[..a];
        if !annotation {
            out += &rest[a..=b];
        }
        rest = &rest[b + 1..];
    }
    out += rest;
    out.trim().to_string()
}

/// The same item description from a trade listing (used to evaluate the estimates on real listings).
pub fn gear_from_listing(class: &str, item: &Value) -> GearText {
    // "[Resistances|Fire Resistance]" -> "Fire Resistance"
    let plain = |s: &str| {
        let mut out = String::new();
        let mut rest = s;
        while let Some((before, after)) = rest.split_once('[') {
            out += before;
            let Some((tag, tail)) = after.split_once(']') else { break };
            out += tag.rsplit('|').next().unwrap_or(tag);
            rest = tail;
        }
        out + rest
    };
    let mut g = GearText {
        class: class.into(), rarity: "Rare".into(), name: item["name"].as_str().unwrap_or("").into(), base: item["baseType"].as_str().unwrap_or("").into(),
        ilvl: item["ilvl"].as_i64().map(|i| i as i32), corrupted: item["corrupted"].as_bool().unwrap_or(false), ..Default::default()
    };
    for p in item["properties"].as_array().into_iter().flatten() {
        let name = plain(p["name"].as_str().unwrap_or(""));
        let v = p["values"].as_array().into_iter().flatten().filter_map(|v| v[0].as_str()).collect::<Vec<_>>().join(", ");
        if name.starts_with("Quality") {
            g.quality = first_num(&v).unwrap_or(0.0);
        } else {
            g.props.push((name, v));
        }
    }
    for kind in ["implicitMods", "explicitMods", "fracturedMods", "desecratedMods", "craftedMods"] {
        for m in item[kind].as_array().into_iter().flatten() {
            if let Some(d) = m.as_str().or(m["description"].as_str()) {
                g.mods.extend(plain(d).lines().map(str::to_string));
            }
        }
    }
    g
}

fn first_num(s: &str) -> Option<f64> {
    let t: String = s.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',').filter(|c| *c != ',').collect();
    t.parse().ok()
}

/// Trade-site category for an item class ("Body Armours" -> "armour.chest").
pub fn category(class: &str) -> Option<&'static str> {
    let c = class.to_lowercase();
    // order matters: "crossbow" before "bow", "quarterstaves" before "staves"
    const ONE: &[(&str, &str)] = &[
        ("ring", "accessory.ring"), ("amulet", "accessory.amulet"), ("belt", "accessory.belt"), ("body armour", "armour.chest"),
        ("helmet", "armour.helmet"), ("glove", "armour.gloves"), ("boot", "armour.boots"), ("quiver", "armour.quiver"),
        ("buckler", "armour.buckler"), ("foci", "armour.focus"), ("focus", "armour.focus"), ("shield", "armour.shield"), ("jewel", "jewel"),
        ("quartersta", "weapon.warstaff"), ("warstaff", "weapon.warstaff"), ("crossbow", "weapon.crossbow"), ("bow", "weapon.bow"),
        ("wand", "weapon.wand"), ("sceptre", "weapon.sceptre"), ("staff", "weapon.staff"), ("staves", "weapon.staff"), ("spear", "weapon.spear"),
        ("flail", "weapon.flail"), ("talisman", "weapon.talisman"), ("dagger", "weapon.dagger"), ("claw", "weapon.claw"),
    ];
    const HANDED: &[(&str, &str, &str)] = &[("mace", "weapon.onemace", "weapon.twomace"), ("axe", "weapon.oneaxe", "weapon.twoaxe"), ("sword", "weapon.onesword", "weapon.twosword")];
    ONE.iter().find(|x| c.contains(x.0)).map(|x| x.1)
        .or_else(|| HANDED.iter().find(|x| c.contains(x.0)).map(|x| if c.contains("two") { x.2 } else { x.1 }))
}

/// Modifiers nobody searches for.
const FILLER: &[&str] = &["light radius", "attribute requirements", "thorns", "life regeneration per second", "regenerate", "stun threshold", "ailment threshold",
    "per enemy killed", "leech", "duration on you", "stun buildup", "flask", "charm", "accuracy rating", "recover",
    "poison duration", "bleeding", "knockback", "pin buildup", "armour break", "presence area"];
/// Price drivers: an item without them is not comparable.
const DRIVERS: &[&str] = &["increased movement speed", "to level of all", "to spirit", "additional arrow", "additional projectile"];

fn fmt_num(v: f64) -> String {
    if (v - v.round()).abs() < 0.05 { format!("{v:.0}") } else { format!("{v:.1}") }
}

/// The things about this item a buyer would search for, price drivers first.
pub fn keys(g: &GearText, data: &TradeData) -> Vec<Key> {
    let cat = category(&g.class).unwrap_or("");
    let armour = cat.starts_with("armour.") && cat != "armour.quiver";
    let caster = matches!(cat, "weapon.wand" | "weapon.staff" | "weapon.sceptre");
    let attack = cat.starts_with("weapon.") && !caster;
    let mut keys: Vec<Key> = vec![];
    let key = |label: &str, target: Target, value: f64, must: bool| Key { label: format!("{label} {}", fmt_num(value)), target, value, must };

    // --- defences and damage come from the finished item, scaled to 20% quality like the trade site does
    let q = 1.2 / (1.0 + g.quality / 100.0);
    let prop = |name: &str| g.props.iter().find(|p| p.0.eq_ignore_ascii_case(name)).map(|p| p.1.as_str());
    if armour {
        for (names, id, floor) in [(["Energy Shield", ""], "es", 60.0), (["Evasion Rating", "Evasion"], "ev", 200.0), (["Armour", ""], "ar", 200.0)] {
            let v = names.iter().find_map(|n| prop(n)).and_then(first_num).unwrap_or(0.0) * q;
            if v >= floor {
                keys.push(key(&names[0].to_lowercase(), Target::Property(id), v, false));
            }
        }
    }
    if attack {
        // "10-20 (augmented), 5-9": the average of each range, added up
        let avg = |name: &str| prop(name).map_or(0.0, |v| v.split(", ").filter_map(|r| {
            let (a, z) = r.trim().split_once(['-', '\u{2013}'])?;
            Some((first_num(a)? + first_num(z)?) / 2.0)
        }).sum::<f64>());
        let aps = prop("Attacks per Second").and_then(first_num).unwrap_or(0.0);
        let ele: f64 = ["Elemental Damage", "Fire Damage", "Cold Damage", "Lightning Damage", "Chaos Damage"].iter().map(|n| avg(n)).sum();
        let (pdps, edps) = (avg("Physical Damage") * q * aps, ele * aps);
        if pdps + edps > 0.0 {
            let physical = pdps >= 0.7 * (pdps + edps);
            let (label, id, v) = if physical { ("physical dps", "pdps", pdps) } else { ("dps", "dps", pdps + edps) };
            keys.push(key(label, Target::Property(id), v, true));
        }
    }

    // --- modifiers
    let (mut ele_res, mut chaos_res, mut life, mut mana, mut es, mut attrs) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for m in &g.mods {
        let t = m.to_lowercase();
        let v = first_num(&t).unwrap_or(0.0);
        let any = |list: &[&str]| list.iter().any(|x| t.contains(x));
        if t.contains("reduced") || t.starts_with('-') {
            continue;
        }
        if t.ends_with("to all elemental resistances") {
            ele_res += 3.0 * v;
        } else if t.contains("resistance") && t.contains("% to ") && !t.contains("maximum") {
            ele_res += v * ["fire", "cold", "lightning"].iter().filter(|r| t.contains(**r)).count() as f64;
            if t.contains("chaos") {
                chaos_res += v;
            }
        } else if t.ends_with("to maximum life") {
            life += v;
        } else if t.ends_with("to maximum mana") {
            mana += v;
        } else if t.ends_with("to maximum energy shield") && !armour {
            es += v;
        } else if t.ends_with("to all attributes") {
            attrs += 3.0 * v;
        } else if ["to strength", "to dexterity", "to intelligence"].iter().any(|a| t.ends_with(a)) {
            attrs += v;
        } else if any(FILLER)
            || (armour && !t.contains("also applies") && any(&["armour", "evasion", "energy shield", "block chance"])) // already in the defences
            || (attack && (t.contains("attack speed") || (t.contains("damage") && !t.contains("critical")))) // already in the dps
        {
            continue;
        } else if let Some((def, nums, score)) = data.match_stat(m) {
            if score < 97.0 || nums.is_empty() {
                continue;
            }
            if t.ends_with("% increased movement speed") {
                // the total also counts fractured and crafted speed
                keys.push(Key { label: m.clone(), target: Target::Stat("pseudo.pseudo_increased_movement_speed".into()), value: v, must: true });
                continue;
            }
            // "Adds 5 to 10": the site compares the average
            let value = nums.iter().sum::<f64>() / nums.len() as f64;
            keys.push(Key { label: m.clone(), target: Target::Stat(def.id.clone()), value, must: any(DRIVERS) });
        }
    }
    let mut total = |label: &str, id: &str, v: f64, floor: f64| {
        if v >= floor {
            keys.push(key(label, Target::Stat(format!("pseudo.pseudo_total_{id}")), v, false));
        }
    };
    total("elemental resistance", "elemental_resistance", ele_res, 20.0);
    total("life", "life", life, 30.0);
    total("energy shield", "energy_shield", es, 20.0);
    total("chaos resistance", "chaos_resistance", chaos_res, 5.0);
    // side stats only matter when there is little else to go by
    for (label, id, v, floor) in [("mana", "mana", mana, 40.0), ("attributes", "attributes", attrs, 15.0)] {
        if keys.len() < 3 && v >= floor {
            keys.push(key(label, Target::Stat(format!("pseudo.pseudo_total_{id}")), v, false));
        }
    }
    keys.sort_by_key(|k| !k.must);
    keys
}

/// Trade query: rares of this class that have the `must` keys and at least `need` of the others,
/// each at `slack` (e.g. 0.8) of this item's value or better.
pub fn body(cat: &str, corrupted: bool, keys: &[Key], need: usize, slack: f64) -> Value {
    let min = |v: f64| {
        let m = v * slack;
        if m >= 10.0 { m.floor() } else { (m * 10.0).floor() / 10.0 }
    };
    let stat = |k: &Key| match &k.target {
        // levels and speed are bought in steps: 25% is not a substitute for 30%
        Target::Stat(id) => Some(json!({"id": id, "value": {"min": if k.must { k.value } else { min(k.value) }}})),
        Target::Property(_) => None,
    };
    let must: Vec<Value> = keys.iter().filter(|k| k.must).filter_map(stat).collect();
    let other: Vec<Value> = keys.iter().filter(|k| !k.must).filter_map(stat).collect();
    let mut stats = vec![];
    if !must.is_empty() {
        stats.push(json!({"type": "and", "filters": must}));
    }
    if !other.is_empty() && need > 0 {
        stats.push(json!({"type": "count", "value": {"min": need.min(other.len())}, "filters": other}));
    }
    let mut filters = json!({"type_filters": {"filters": {"category": {"option": cat}, "rarity": {"option": "rare"}}}});
    for k in keys {
        if let Target::Property(id) = k.target {
            filters["equipment_filters"]["filters"][id] = json!({"min": min(k.value)});
        }
    }
    if !corrupted {
        filters["misc_filters"] = json!({"filters": {"corrupted": {"option": "false"}}});
    }
    json!({"query": {"status": {"option": "available"}, "stats": stats, "filters": filters}, "sort": {"price": "asc"}})
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Estimate {
    pub confidence: Confidence,
    pub matched: usize, // how many of the keys comparables had to have
    pub of: usize,
    pub keys: Vec<String>,
    pub sellers: usize,
    pub at_least: bool, // comparables lack something this item has: it should be worth more
}

/// (price in exalted, seller) of the cheapest listings -> (estimate, low, high, sellers).
pub fn estimate(listings: &[(f64, String)]) -> Option<(f64, f64, f64, usize)> {
    let mut best: std::collections::HashMap<&str, f64> = std::collections::HashMap::new();
    for (p, s) in listings.iter().filter(|l| l.0 > 0.0) {
        let e = best.entry(s.as_str()).or_insert(*p);
        *e = e.min(*p);
    }
    let mut v: Vec<f64> = best.into_values().collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    // bait: a lone price far below the next one is not really for sale
    while v.len() >= 4 && v[0] < 0.4 * v[1] {
        v.remove(0);
    }
    if v.is_empty() {
        return None;
    }
    let used = &v[..v.len().min(6)];
    let h = used.len() / 2;
    let mid = if used.len() % 2 == 1 { used[h] } else { (used[h - 1] * used[h]).sqrt() };
    Some((mid, v[0], used[used.len() - 1], v.len()))
}

pub fn confidence(matched: usize, of: usize, total: u32, lo: f64, hi: f64) -> Confidence {
    let spread = hi / lo.max(1e-9);
    if matched == of && total >= 8 && spread < 3.0 {
        Confidence::High
    } else if matched + 1 >= of && total >= 4 && spread < 6.0 {
        Confidence::Medium
    } else {
        Confidence::Low
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> TradeData {
        TradeData::from_json(&json!({"result": []}), &json!({"result": [{"id": "explicit", "entries": [
            {"id": "explicit.ms", "text": "#% increased Movement Speed"}, {"id": "explicit.crit", "text": "#% increased Critical Hit Chance"},
            {"id": "explicit.lvl", "text": "# to Level of all Minion Skills"}, {"id": "explicit.rarity", "text": "#% increased Rarity of Items found"},
            {"id": "explicit.light", "text": "#% increased Light Radius"}]}]}))
    }

    const BOOTS: &str = "Item Class: Boots\r\nRarity: Rare\r\nSkull Road\r\nMonument Greaves\r\n--------\r\nQuality: +10% (augmented)\r\nArmour: 1,100 (augmented)\r\n--------\r\nRequirements:\r\nLevel: 54\r\nStr: 50\r\n--------\r\nSockets: S \r\n--------\r\nItem Level: 78\r\n--------\r\n+12% to Fire Resistance (rune)\r\n--------\r\n{ Prefix Modifier \"Gazelle's\" (Tier: 3) \u{2014} Speed }\r\n30(26-30)% increased Movement Speed (fractured)\r\n+139(120-139) to maximum Life\r\n+30% to Fire Resistance\r\n+12% to all Elemental Resistances\r\n+17% to Fire and Chaos Resistances\r\n45% increased Armour\r\n20% increased Light Radius\r\n30% reduced Attribute Requirements\r\n--------\r\nCorrupted\r\n";

    #[test]
    fn advanced_copy_is_read_and_reduced_to_what_matters() {
        let g = parse_gear(BOOTS).unwrap();
        assert_eq!((g.base.as_str(), g.ilvl, g.corrupted, g.quality), ("Monument Greaves", Some(78), true, 10.0));
        assert!(g.mods.contains(&"30% increased Movement Speed".to_string()) && g.mods.contains(&"+139 to maximum Life".to_string()));
        let k = keys(&g, &data());
        let value = |t: Target| k.iter().find(|k| k.target == t).unwrap_or_else(|| panic!("{t:?} missing: {k:?}")).value;
        let pseudo = |s: &str| Target::Stat(format!("pseudo.pseudo_total_{s}"));
        assert!(k[0].must && k[0].target == Target::Stat("pseudo.pseudo_increased_movement_speed".into()));
        assert_eq!(value(pseudo("elemental_resistance")), 30.0 + 36.0 + 17.0); // the rune is not the item's
        assert_eq!(value(pseudo("chaos_resistance")), 17.0);
        assert_eq!(value(pseudo("life")), 139.0);
        assert!((value(Target::Property("ar")) - 1200.0).abs() < 0.01); // 10% quality -> 20%
        assert_eq!(k.len(), 5, "filler stays out: {k:?}");
    }

    #[test]
    fn weapons_are_judged_by_damage_per_second() {
        let t = "Item Class: Bows\nRarity: Rare\nX\nGemini Bow\n--------\nQuality: +20% (augmented)\nPhysical Damage: 100-200 (augmented)\nFire Damage: 10-20 (augmented)\nAttacks per Second: 1.50\n--------\nItem Level: 80\n--------\n150% increased Physical Damage\n30% increased Critical Hit Chance\n";
        let k = keys(&parse_gear(t).unwrap(), &data());
        assert_eq!((k[0].target.clone(), k[0].value.round()), (Target::Property("pdps"), 225.0));
        assert_eq!(k.len(), 2);
    }

    #[test]
    fn classes_map_to_categories() {
        for (c, want) in [("Rings", "accessory.ring"), ("Boots", "armour.boots"), ("Crossbows", "weapon.crossbow"), ("Quarterstaves", "weapon.warstaff"), ("Staves", "weapon.staff"),
                          ("Two Hand Maces", "weapon.twomace"), ("One Hand Maces", "weapon.onemace"), ("Foci", "armour.focus"), ("Body Armours", "armour.chest"), ("Jewels", "jewel")] {
            assert_eq!(category(c), Some(want), "{c}");
        }
        assert_eq!(category("Stackable Currency"), None);
    }

    #[test]
    fn queries_relax_the_count_but_not_the_price_drivers() {
        let g = parse_gear(BOOTS).unwrap();
        let k = keys(&g, &data());
        let b = body("armour.boots", true, &k, 2, 0.85);
        assert_eq!(b["query"]["stats"][0]["filters"][0], json!({"id": "pseudo.pseudo_increased_movement_speed", "value": {"min": 30.0}}));
        assert_eq!(b["query"]["stats"][1]["value"]["min"], 2);
        assert!((b["query"]["filters"]["equipment_filters"]["filters"]["ar"]["min"].as_f64().unwrap() - 1020.0).abs() <= 1.0);
        assert!(b["query"]["filters"].get("misc_filters").is_none()); // corrupted items compare with anything
    }

    #[test]
    fn estimates_ignore_bait_and_repeat_sellers() {
        let l = |v: &[(f64, &str)]| v.iter().map(|x| (x.0, x.1.to_string())).collect::<Vec<_>>();
        let (e, lo, _, n) = estimate(&l(&[(1.0, "bait"), (100.0, "a"), (110.0, "a"), (120.0, "b"), (130.0, "c"), (900.0, "d")])).unwrap();
        assert_eq!((lo, n), (100.0, 4));
        assert!(e > 115.0 && e < 135.0, "{e}");
        assert_eq!(estimate(&l(&[(5.0, "a")])), Some((5.0, 5.0, 5.0, 1)));
        assert_eq!(estimate(&[]), None);
        assert_eq!(confidence(4, 4, 20, 10.0, 20.0), Confidence::High);
        assert_eq!(confidence(2, 4, 20, 10.0, 20.0), Confidence::Low);
    }
}
