//! Price book backed by poe.ninja's public PoE2 economy API
//! (<https://poe.ninja/docs/api>).
//!
//! Two endpoint families: the *exchange overview* (stackables: currency,
//! essences, runes, omens ...) and the *stash item overview* (uniques and
//! precursor tablets). Values are kept in Divine Orbs and converted with
//! `core.rates`. Responses are cached on disk in the same format the Python
//! build uses, and refreshed with ETag conditional requests (PoE2 data only
//! changes about hourly).

use anyhow::{Result, bail};
use parking_lot::RwLock;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use crate::config::Rates;
use crate::matcher::{normalize, ratio100};
use crate::uniques::{SpecMod, UniqueSpec};
use crate::util::unix_now;

const BASE: &str = "https://poe.ninja/poe2/api";
const USER_AGENT: &str = "LootLens/0.3 (PoE2 loot price overlay)";
const EXCHANGE_TYPES: &[&str] = &[
    "Currency", "Fragments", "Abyss", "UncutGems", "LineageSupportGems", "Essences", "SoulCores", "Idols", "Runes",
    "Ritual", "Expedition", "Delirium", "Breach", "Verisium", "Forgemarks",
];
const ITEM_TYPES: &[&str] = &[
    "UniqueWeapons", "UniqueArmours", "UniqueAccessories", "UniqueFlasks", "UniqueCharms", "UniqueJewels",
    "UniqueSanctumRelics", "UniqueTablets", "PrecursorTablets",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PKind {
    #[default]
    Currency,
    Unique,
    UniqueBase, // unidentified unique: the label only shows the base type
    BaseItem,   // e.g. precursor tablets, priced by base type
}

#[derive(Clone, Debug, Default)]
#[allow(dead_code)] // id/category kept for the stash-highlighting work
pub struct PriceEntry {
    pub name: String,
    pub id: String,
    pub divine: f64, // value of ONE unit in Divine Orbs
    pub category: String,
    pub kind: PKind,
    pub volume: f64,    // exchange volume (div) or listing count: confidence
    pub change_7d: f64, // percent
    pub candidates: Vec<(String, f64)>, // UniqueBase: (unique name, divine), best first
}

#[derive(Default)]
struct Inner {
    entries: HashMap<String, PriceEntry>,
    uniques: Vec<UniqueSpec>, // every unique with its modifiers
    by_id: HashMap<String, f64>,
    rates: Rates,
    league: String,
    updated_at: f64,
    icon_srcs: Vec<IconSrc>,
}

/// Where to fetch the art of one exchange item.
#[derive(Clone, Debug)]
pub struct IconSrc {
    pub file: String, // cache file name
    pub name: String,
    pub url: String,
}

pub struct PriceBook {
    cache_dir: PathBuf,
    requested_league: String,
    inner: RwLock<Inner>,
    agent: ureq::Agent,
}

impl PriceBook {
    pub fn new(cache_dir: PathBuf, league: &str) -> Self {
        let _ = std::fs::create_dir_all(&cache_dir);
        let agent = ureq::AgentBuilder::new().user_agent(USER_AGENT).timeout(Duration::from_secs(20)).build();
        Self { cache_dir, requested_league: league.to_string(), inner: RwLock::new(Inner::default()), agent }
    }

    // ------------------------------------------------------------------ fetch
    pub fn resolve_league(&self) -> Result<String> {
        if !self.requested_league.is_empty() && self.requested_league != "auto" {
            return Ok(self.requested_league.clone());
        }
        let v: Value = self.agent.get(&format!("{BASE}/data/index-state")).call()?.into_json()?;
        for lg in v["economyLeagues"].as_array().into_iter().flatten() {
            if !lg["hardcore"].as_bool().unwrap_or(false) {
                if let Some(n) = lg["name"].as_str() {
                    return Ok(n.to_string());
                }
            }
        }
        bail!("no softcore economy league listed")
    }

    /// Load prices from the disk cache or poe.ninja. Returns true if any prices are available.
    pub fn refresh(&self, max_age_s: f64, force: bool) -> bool {
        let cache = self.cache_dir.join("prices.json");
        let old: Option<Value> = std::fs::read_to_string(&cache)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .filter(|v: &Value| v["version"] == 2);
        let complete = |d: &Value| {
            d["exchange"].as_object().is_some_and(|o| o.len() >= EXCHANGE_TYPES.len())
                && d["items"].as_object().is_some_and(|o| o.len() >= ITEM_TYPES.len())
        };
        let fresh = old.as_ref().is_some_and(|d| {
            complete(d) &&
            unix_now() - d["fetched_at"].as_f64().unwrap_or(0.0) < max_age_s
                && (self.requested_league == "auto" || d["league"] == self.requested_league.as_str())
        });
        if let (Some(d), true, false) = (&old, fresh, force) {
            self.load(d);
            return true;
        }
        match self.fetch_all(old.as_ref()) {
            Ok(data) => {
                let _ = std::fs::write(&cache, data.to_string());
                self.load(&data);
                true
            }
            Err(e) => {
                log::warn!("price fetch failed: {e}");
                if let Some(d) = &old {
                    if self.inner.read().entries.is_empty() {
                        self.load(d);
                    }
                }
                !self.inner.read().entries.is_empty()
            }
        }
    }

    fn fetch_one(&self, url: &str, league: &str, ty: &str, prev: Option<&Value>) -> Option<Value> {
        let mut req = self.agent.get(url).query("league", league).query("type", ty);
        if let Some(etag) = prev.and_then(|p| p["etag"].as_str()).filter(|e| !e.is_empty()) {
            req = req.set("If-None-Match", etag);
        }
        match req.call() {
            // ureq only turns >= 400 into errors: "not modified" arrives here, with an empty body
            Ok(r) if r.status() == 304 => prev.cloned(),
            Ok(r) => {
                let etag = r.header("ETag").unwrap_or("").to_string();
                match r.into_json::<Value>() {
                    Ok(payload) if payload["lines"].is_array() => Some(json!({"etag": etag, "payload": payload})),
                    other => {
                        // 200 but not a price table (rate-limit page, truncated body ...): keep what we had
                        log::warn!("poe.ninja {ty}: unusable response ({}); keeping previous data", other.err().map_or("no lines".into(), |e| e.to_string()));
                        prev.cloned()
                    }
                }
            }
            Err(e) => {
                log::warn!("poe.ninja {ty}: {e}; keeping previous data");
                prev.cloned()
            }
        }
    }

    fn fetch_all(&self, previous: Option<&Value>) -> Result<Value> {
        let league = self.resolve_league()?;
        let prev = previous.filter(|p| p["league"] == league.as_str());
        let mut out = json!({"version": 2, "league": league, "fetched_at": unix_now(), "exchange": {}, "items": {}});
        for t in EXCHANGE_TYPES {
            let p = prev.map(|p| &p["exchange"][*t]).filter(|v| !v.is_null());
            if let Some(r) = self.fetch_one(&format!("{BASE}/economy/exchange/current/overview"), &league, t, p) {
                out["exchange"][*t] = r;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        for t in ITEM_TYPES {
            let p = prev.map(|p| &p["items"][*t]).filter(|v| !v.is_null());
            if let Some(r) = self.fetch_one(&format!("{BASE}/economy/stash/current/item/overview"), &league, t, p) {
                out["items"][*t] = r;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        log::info!("prices for {league}: {} exchange + {} item categories", out["exchange"].as_object().map_or(0, |o| o.len()),
                   out["items"].as_object().map_or(0, |o| o.len()));
        self.fetch_icons(&out);
        Ok(out)
    }

    /// Unit icons (webp on poe.ninja), converted to 32px png for the overlay.
    fn fetch_icons(&self, data: &Value) {
        for it in data["exchange"]["Currency"]["payload"]["core"]["items"].as_array().into_iter().flatten() {
            let (Some(id), Some(url)) = (it["id"].as_str(), it["image"].as_str()) else { continue };
            let dst = self.cache_dir.join(format!("icon_{id}.png"));
            if dst.exists() {
                continue;
            }
            let fetched = (|| -> Result<()> {
                let mut bytes = Vec::new();
                self.agent.get(url).call()?.into_reader().read_to_end(&mut bytes)?;
                image::load_from_memory(&bytes)?.resize(32, 32, image::imageops::FilterType::Lanczos3).save(&dst)?;
                Ok(())
            })();
            if let Err(e) = fetched {
                log::info!("icon {id}: {e}");
            }
        }
    }

    // ------------------------------------------------------------------ parse
    pub fn load(&self, data: &Value) {
        let mut entries: HashMap<String, PriceEntry> = HashMap::new();
        let mut by_id: HashMap<String, f64> = HashMap::new();
        let mut put = |e: PriceEntry| {
            let key = e.name.to_lowercase();
            let replace = match entries.get(&key) {
                None => true,
                Some(old) => old.kind != PKind::Currency && (e.kind == PKind::Currency || e.volume > old.volume),
            };
            if replace {
                entries.insert(key, e);
            }
        };

        let mut rates = Rates::default();
        let mut icon_srcs = Vec::new();
        for (cat, block) in data["exchange"].as_object().into_iter().flatten() {
            let p = &block["payload"];
            if cat == "Currency" {
                rates.exalted = p["core"]["rates"]["exalted"].as_f64().unwrap_or(0.0);
                rates.chaos = p["core"]["rates"]["chaos"].as_f64().unwrap_or(0.0);
            }
            for it in p["items"].as_array().into_iter().flatten() {
                if let (Some(id), Some(name), Some(url)) = (it["id"].as_str(), it["name"].as_str(), it["image"].as_str()) {
                    icon_srcs.push(IconSrc { file: format!("{cat}__{id}.webp"), name: name.to_string(), url: url.to_string() });
                }
            }
            let names: HashMap<&str, &str> = p["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|it| Some((it["id"].as_str()?, it["name"].as_str()?)))
                .collect();
            for ln in p["lines"].as_array().into_iter().flatten() {
                let (Some(id), Some(val)) = (ln["id"].as_str(), ln["primaryValue"].as_f64()) else { continue };
                let Some(name) = names.get(id) else { continue };
                if cat == "Currency" {
                    by_id.insert(id.to_string(), val);
                }
                put(PriceEntry {
                    name: name.to_string(),
                    id: id.to_string(),
                    divine: val,
                    category: cat.clone(),
                    kind: PKind::Currency,
                    volume: ln["volumePrimaryValue"].as_f64().unwrap_or(0.0),
                    change_7d: ln["sparkline"]["totalChange"].as_f64().unwrap_or(0.0),
                    candidates: vec![],
                });
            }
        }

        let mut uniques: Vec<UniqueSpec> = vec![];
        let mut by_base: HashMap<String, Vec<(String, f64, f64)>> = HashMap::new();
        let mut tablets: HashMap<String, Vec<f64>> = HashMap::new();
        for (cat, block) in data["items"].as_object().into_iter().flatten() {
            for ln in block["payload"]["lines"].as_array().into_iter().flatten() {
                let Some(val) = ln["primaryValue"].as_f64() else { continue };
                if ln["corrupted"].as_bool().unwrap_or(false) {
                    continue;
                }
                let name = ln["name"].as_str().unwrap_or("").to_string();
                let base = ln["baseType"].as_str().unwrap_or("").to_string();
                let listings = ln["listingCount"].as_f64().unwrap_or(0.0);
                if cat == "PrecursorTablets" || name == base {
                    tablets.entry(base).or_default().push(val);
                    continue;
                }
                uniques.push(UniqueSpec {
                    name: name.clone(), base: base.clone(), divine: val, listings,
                    mods: ["implicitModifiers", "explicitModifiers"].iter().flat_map(|k| ln[*k].as_array().into_iter().flatten()).filter_map(SpecMod::parse).collect(),
                });
                put(PriceEntry {
                    name: name.clone(),
                    id: String::new(),
                    divine: val,
                    category: cat.clone(),
                    kind: PKind::Unique,
                    volume: listings,
                    change_7d: ln["sparkLine"]["totalChange"].as_f64().unwrap_or(0.0),
                    candidates: vec![],
                });
                by_base.entry(base).or_default().push((name, val, listings));
            }
        }
        for (base, mut vals) in tablets {
            vals.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let n = vals.len();
            let med = if n % 2 == 1 { vals[n / 2] } else { (vals[n / 2 - 1] + vals[n / 2]) / 2.0 };
            put(PriceEntry {
                name: base, id: String::new(), divine: med, category: "PrecursorTablets".into(),
                kind: PKind::BaseItem, volume: n as f64, change_7d: 0.0, candidates: vec![],
            });
        }
        for (base, uniques) in by_base {
            let mut best: HashMap<String, (f64, f64)> = HashMap::new(); // most-listed line per unique name
            for (n, v, cnt) in uniques {
                if best.get(&n).is_none_or(|b| cnt > b.1) {
                    best.insert(n, (v, cnt));
                }
            }
            let fewest = best.values().map(|b| b.1).fold(f64::MAX, f64::min); // listings of the least listed unique
            let mut cands: Vec<(String, f64)> = best.into_iter().map(|(n, (v, _))| (n, v)).collect();
            cands.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap().then(a.0.cmp(&b.0)));
            let key = base.to_lowercase();
            if !entries.contains_key(&key) && !cands.is_empty() {
                entries.insert(key, PriceEntry {
                    name: base, id: String::new(), divine: cands[0].1, category: "Unique base".into(),
                    kind: PKind::UniqueBase, volume: fewest, change_7d: 0.0, candidates: cands,
                });
            }
        }

        let mut g = self.inner.write();
        g.entries = entries;
        g.uniques = uniques;
        g.by_id = by_id;
        g.icon_srcs = icon_srcs;
        if rates.exalted > 0.0 {
            g.rates = rates;
        }
        g.league = data["league"].as_str().unwrap_or("").to_string();
        g.updated_at = data["fetched_at"].as_f64().unwrap_or(0.0);
    }

    // ----------------------------------------------------------------- lookup
    pub fn names(&self) -> Vec<String> {
        self.inner.read().entries.values().map(|e| e.name.clone()).collect()
    }
    pub fn get(&self, name: &str) -> Option<PriceEntry> {
        self.inner.read().entries.get(&name.to_lowercase()).cloned()
    }
    /// A unique by its (possibly slightly misread) name and its base type.
    pub fn unique(&self, name: &str, base: &str) -> Option<UniqueSpec> {
        let n = normalize(name);
        let inner = self.inner.read();
        inner.uniques.iter().filter(|u| u.base.eq_ignore_ascii_case(base))
            .map(|u| (ratio100(&n, &normalize(&u.name)), u)).filter(|u| u.0 >= 85.0)
            .max_by(|a, b| a.0.partial_cmp(&b.0).unwrap().then(a.1.listings.partial_cmp(&b.1.listings).unwrap())).map(|u| u.1.clone())
    }
    pub fn rates(&self) -> Rates {
        self.inner.read().rates
    }
    pub fn league(&self) -> String {
        self.inner.read().league.clone()
    }
    pub fn updated_at(&self) -> f64 {
        self.inner.read().updated_at
    }
    pub fn len(&self) -> usize {
        self.inner.read().entries.len()
    }
    /// All priced entries (for the price explorer).
    pub fn snapshot(&self) -> Vec<PriceEntry> {
        self.inner.read().entries.values().cloned().collect()
    }
    pub fn icon_sources(&self) -> Vec<IconSrc> {
        self.inner.read().icon_srcs.clone()
    }
    pub fn cache_dir(&self) -> PathBuf {
        self.cache_dir.clone()
    }
    pub fn agent(&self) -> ureq::Agent {
        self.agent.clone()
    }
    pub fn to_exalted(&self, divine: f64) -> f64 {
        divine * self.inner.read().rates.exalted.max(1e-9)
    }
    pub fn exalted_value(&self, name: &str, qty: u32) -> Option<f64> {
        self.get(name).map(|e| self.to_exalted(e.divine) * qty as f64)
    }
    /// Value in Divine Orbs of a currency by its poe.ninja / trade id ("exalted", "divine", "alch" ...).
    pub fn currency_divine(&self, id: &str) -> Option<f64> {
        self.inner.read().by_id.get(id).copied()
    }
    pub fn icon_path(&self, id: &str) -> Option<PathBuf> {
        let p = self.cache_dir.join(format!("icon_{id}.png"));
        p.exists().then_some(p)
    }

    pub fn format_ex(&self, ex: f64, unit: &str) -> String {
        let (n, u) = self.format_parts(ex, unit);
        format!("{n} {u}")
    }

    /// "+3.04 div" / "\u{2212}12.0 c"
    pub fn format_signed(&self, ex: f64, unit: &str) -> String {
        format!("{}{}", if ex < 0.0 { "\u{2212}" } else { "+" }, self.format_ex(ex.abs(), unit))
    }

    /// The same amount in divine and in chaos, for "what do I get if I sell all of it".
    pub fn format_div_chaos(&self, ex: f64) -> (String, String) {
        let r = self.rates();
        let div = if r.exalted > 0.0 { ex / r.exalted } else { 0.0 };
        (format!("{div:.2} div"), format!("{:.0} c", div * r.chaos))
    }

    /// Would a stack worth `ex` sell without moving the market? True when the item trades enough
    /// (>= 10 div of volume) and the stack is at most a tenth of that volume.
    pub fn sells_easily(&self, name: &str, ex: f64) -> bool {
        let Some(e) = self.get(name) else { return false };
        let rate = self.rates().exalted.max(1e-9);
        e.volume >= crate::valuation::THIN_EXCHANGE_DIV && ex / rate <= 0.1 * e.volume
    }

    /// Human formatting: big values in divines, small ones in exalts/chaos.
    pub fn format_parts(&self, ex: f64, unit: &str) -> (String, &'static str) {
        let r = self.rates();
        let div_rate = r.exalted;
        if unit == "divine" || (div_rate > 0.0 && ex >= div_rate) {
            if div_rate <= 0.0 {
                return (format!("{ex:.0}"), "ex");
            }
            let d = ex / div_rate;
            if d < 0.01 {
                return ("<0.01".into(), "div");
            }
            let s = if d >= 100.0 { format!("{d:.0}") } else if d >= 10.0 { format!("{d:.1}") } else { format!("{d:.2}") };
            return (s, "div");
        }
        if unit == "chaos" {
            let c = if div_rate > 0.0 { ex / div_rate * r.chaos } else { 0.0 };
            let s = if c >= 100.0 { format!("{c:.0}") } else if c >= 1.0 { format!("{c:.1}") } else { format!("{c:.2}") };
            return (s, "c");
        }
        if ex >= 100.0 {
            (format!("{ex:.0}"), "ex")
        } else if ex >= 10.0 {
            (format!("{ex:.1}"), "ex")
        } else if ex >= 0.1 {
            (format!("{ex:.2}"), "ex")
        } else {
            ("<0.1".into(), "ex")
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Like `fixture()` but one currency line has the given traded volume (in divine).
    pub fn fixture_with_volume(name: &str, volume: f64) -> PriceBook {
        let pb = fixture();
        let mut e = pb.get(name).unwrap();
        e.volume = volume;
        pb.inner.write().entries.insert(name.to_lowercase(), e);
        pb
    }

    pub fn fixture() -> PriceBook {
        let pb = PriceBook::new(std::env::temp_dir().join("lootlens-test-cache"), "auto");
        let names = ["Divine Orb", "Exalted Orb", "Greater Exalted Orb", "Chaos Orb", "Orb of Alchemy", "Orb of Annulment",
                     "Regal Orb", "Vaal Orb", "Essence of Electricity", "Uncut Skill Gem (Level 12)", "Kopec's Orb of Sacrifice",
                     "Mirror of Kalandra"];
        let vals = [1.0, 1.0 / 300.0, 0.02, 0.04, 0.004, 0.38, 0.003, 0.01, 0.026, 0.05, 0.1, 400.0];
        let items: Vec<Value> = names.iter().map(|n| json!({"id": n.to_lowercase().replace(' ', "-"), "name": n})).collect();
        let lines: Vec<Value> = items.iter().zip(vals).map(|(it, v)| json!({"id": it["id"], "primaryValue": v, "volumePrimaryValue": 100})).collect();
        let uniques = json!([
            {"name": "Temporalis", "baseType": "Silk Robe", "primaryValue": 2000, "listingCount": 19},
            {"name": "Cloak of Flame", "baseType": "Silk Robe", "primaryValue": 0.05, "listingCount": 300},
            {"name": "Pragmatism", "baseType": "Ring", "primaryValue": 50, "listingCount": 1},
            {"name": "Pragmatism", "baseType": "Ring", "primaryValue": 34, "listingCount": 479},
            {"name": "Overseer Tablet", "baseType": "Overseer Tablet", "primaryValue": 2.5, "listingCount": 5},
            {"name": "Overseer Tablet", "baseType": "Overseer Tablet", "primaryValue": 1.5, "listingCount": 5},
            {"name": "Overseer Tablet", "baseType": "Overseer Tablet", "primaryValue": 0.5, "listingCount": 5},
        ]);
        let u = uniques.as_array().unwrap();
        pb.load(&json!({"league": "Test", "fetched_at": 1.0,
            "exchange": {"Currency": {"payload": {"core": {"rates": {"exalted": 300, "chaos": 25}}, "items": items, "lines": lines}}},
            "items": {"UniqueArmours": {"payload": {"lines": &u[..2]}},
                      "UniqueAccessories": {"payload": {"lines": &u[2..4]}},
                      "PrecursorTablets": {"payload": {"lines": &u[4..]}}}}));
        pb
    }

    #[test]
    fn not_modified_keeps_the_cached_table() {
        use std::io::{Read, Write};
        let srv = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", srv.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let (mut c, _) = srv.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = c.read(&mut buf).unwrap();
            c.write_all(b"HTTP/1.1 304 Not Modified\r\nETag: \"x\"\r\nConnection: close\r\n\r\n").unwrap();
            String::from_utf8_lossy(&buf[..n]).to_lowercase()
        });
        let book = PriceBook::new(std::env::temp_dir().join("lootlens-304-test"), "L");
        let prev = json!({"etag": "\"x\"", "payload": {"lines": [1]}});
        assert_eq!(book.fetch_one(&url, "L", "Currency", Some(&prev)), Some(prev.clone()));
        assert!(h.join().unwrap().contains("if-none-match: \"x\""));
    }

    #[test]
    fn conversion_and_formatting() {
        let b = fixture();
        assert!((b.exalted_value("Divine Orb", 1).unwrap() - 300.0).abs() < 1e-9);
        assert!((b.exalted_value("chaos orb", 3).unwrap() - 36.0).abs() < 1e-9);
        assert!(b.exalted_value("Nope", 1).is_none());
        assert_eq!(b.format_ex(300.0, "exalted"), "1.00 div");
        assert_eq!(b.format_ex(450.0, "exalted"), "1.50 div");
        assert_eq!(b.format_ex(12.0, "exalted"), "12.0 ex");
        assert_eq!(b.format_ex(0.5, "exalted"), "0.50 ex");
        assert_eq!(b.format_ex(0.01, "exalted"), "<0.1 ex");
        assert_eq!(b.format_ex(60.0, "chaos"), "5.0 c");
    }

    #[test]
    fn unique_prices() {
        let b = fixture();
        let t = b.get("Temporalis").unwrap();
        assert_eq!((t.kind, t.divine), (PKind::Unique, 2000.0));
        assert_eq!(b.get("Pragmatism").unwrap().divine, 34.0); // most-listed line beats a 1-listing outlier
        let robe = b.get("Silk Robe").unwrap();
        assert_eq!(robe.kind, PKind::UniqueBase);
        assert_eq!(robe.divine, 2000.0);
        assert!(robe.volume > 0.0); // the loot filter ignores bases without listings
        assert_eq!(robe.candidates.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["Temporalis", "Cloak of Flame"]);
        let tab = b.get("Overseer Tablet").unwrap();
        assert_eq!((tab.kind, tab.divine), (PKind::BaseItem, 1.5)); // median of listings
        assert_eq!(b.get("Divine Orb").unwrap().kind, PKind::Currency);
        assert_eq!(b.currency_divine("exalted").is_none(), true); // ids in the fixture are slugged names
    }
}
