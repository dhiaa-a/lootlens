//! Trade-site lookups for base and magic items.
//!
//! Hovering a normal or magic item in the stash/inventory looks up comparable
//! *listings* on the official PoE2 trade site and shows the cheapest, average
//! and highest asking price of the cheapest results, with warnings when the
//! numbers are unreliable. These are asking prices; the trade API exposes no
//! sales history.
//!
//! GGG's rules (<https://www.pathofexile.com/developer/docs>): identify the app
//! in the User-Agent, respect `X-Rate-Limit-*`/`Retry-After`, no hammering. We
//! throttle to one request per 1.4 s (the search limit is 5 per 10 s), cache
//! results for 10 minutes and only look up after the cursor has rested on an
//! item for a moment.

use anyhow::{Result, anyhow, bail};
use crossbeam_channel::Receiver;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use crate::matcher::{normalize, ratio100};
use crate::shared::Shared;
use crate::util::app_dir;

pub const LOOKUP_ID: u64 = u64::MAX - 7; // follower id of the tooltip anchor
const API: &str = "https://www.pathofexile.com/api/trade2";
const CACHE_TTL: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, Default, PartialEq)]
pub enum LookupState {
    #[default]
    Pending,
    Ready,
    NoListings,
    Failed(String),
}

/// What the overlay shows next to a hovered base/magic item.
#[derive(Clone, Debug, Default)]
pub struct LookupCard {
    pub title: String,
    pub state: LookupState,
    pub low_ex: f64,
    pub avg_ex: f64,
    pub high_ex: f64,
    pub total: u32,   // total matching listings on the trade site
    pub sampled: u32, // how many (cheapest first) the stats are computed from
    pub caution: Vec<String>,
    pub extra_l: f32, // tooltip panel extent beyond the tracked header box (px), so the card sits outside it
    pub extra_r: f32,
}

// ------------------------------------------------------------- static data
#[derive(Clone, Debug)]
pub struct StatDef {
    pub id: String,
    pub norm: String, // template with numbers as '#', lower-case
    pub prio: u8,     // 0 explicit, 1 implicit, 2.. others
    pub nnums: usize,
}

pub struct TradeData {
    bases: Vec<(String, String, usize)>, // (normalised, canonical, word count)
    stats: Vec<StatDef>,
}

static NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[+-]?\d+(?:\.\d+)?").unwrap());

/// "+30% to Fire Resistance" -> ("#% to fire resistance", [30.0])
pub fn stat_template(text: &str) -> (String, Vec<f64>) {
    let nums: Vec<f64> = NUM.find_iter(text).filter_map(|m| m.as_str().trim_start_matches('+').parse().ok()).collect();
    let t = NUM.replace_all(text, "#");
    let t: String = t.chars().map(|c| if c.is_alphanumeric() || c == '#' || c == '%' || c == '\'' { c.to_ascii_lowercase() } else { ' ' }).collect();
    (t.split_whitespace().collect::<Vec<_>>().join(" "), nums)
}

impl TradeData {
    pub fn from_json(items: &Value, stats: &Value) -> Self {
        let mut bases = std::collections::BTreeMap::new();
        for g in items["result"].as_array().into_iter().flatten() {
            for e in g["entries"].as_array().into_iter().flatten() {
                if e.get("name").is_none() {
                    if let Some(t) = e["type"].as_str() {
                        bases.insert(normalize(t), t.to_string());
                    }
                }
            }
        }
        let mut defs = Vec::new();
        for g in stats["result"].as_array().into_iter().flatten() {
            let prio = match g["id"].as_str() {
                Some("explicit") => 0,
                Some("implicit") => 1,
                Some("desecrated") => 2,
                Some("fractured") => 3,
                Some("crafted") => 4,
                _ => continue,
            };
            for e in g["entries"].as_array().into_iter().flatten() {
                if let (Some(id), Some(text)) = (e["id"].as_str(), e["text"].as_str()) {
                    let (norm, _) = stat_template(text);
                    defs.push(StatDef { id: id.to_string(), nnums: text.matches('#').count(), norm, prio });
                }
            }
        }
        Self { bases: bases.into_iter().map(|(n, c)| { let k = n.split(' ').count(); (n, c, k) }).collect(), stats: defs }
    }

    pub fn n_bases(&self) -> usize {
        self.bases.len()
    }

    /// The longest known base type found in a (possibly OCR-damaged) header such as
    /// "Sturdy Heavy Belt of the Whale". Exact and fuzzy (>= 90%) word-window matches are
    /// weighed together so a short exact base ("Heavy") cannot shadow a damaged longer one.
    pub fn find_base(&self, header: &str) -> Option<String> {
        let h = normalize(header);
        let words: Vec<&str> = h.split_whitespace().collect();
        let mut best: Option<(usize, f64, &str)> = None; // (base length, score, canonical)
        for len in 1..=4.min(words.len()) {
            for win in words.windows(len) {
                let cand = win.join(" ");
                for (n, c, k) in &self.bases {
                    if *k != len {
                        continue;
                    }
                    let score = if *n == cand {
                        100.0
                    } else if cand.len() >= 5 && (n.len() as i64 - cand.len() as i64).abs() <= 2 {
                        ratio100(&cand, n)
                    } else {
                        continue;
                    };
                    if score >= 90.0 && best.is_none_or(|b| n.len() > b.0 || (n.len() == b.0 && score > b.1)) {
                        best = Some((n.len(), score, c));
                    }
                }
            }
        }
        best.map(|b| b.2.to_string())
    }

    /// Best stat definition for one OCR'd mod line (None below the confidence threshold).
    pub fn match_stat(&self, line: &str) -> Option<(&StatDef, Vec<f64>, f64)> {
        let (norm, nums) = stat_template(line);
        if norm.len() < 6 {
            return None;
        }
        let mut best: Option<(f64, &StatDef)> = None;
        for d in &self.stats {
            if (d.norm.len() as i64 - norm.len() as i64).abs() > 4 || d.nnums != nums.len() {
                continue; // the number of rolled values must match the template's '#' count
            }
            let s = ratio100(&norm, &d.norm);
            if s >= 92.0 && best.is_none_or(|b| s > b.0 || (s == b.0 && d.prio < b.1.prio)) {
                best = Some((s, d));
            }
        }
        best.map(|(s, d)| (d, nums, s))
    }
}

fn cache_file(name: &str) -> PathBuf {
    app_dir().join("cache").join(name)
}

pub fn load_trade_data(agent: &ureq::Agent) -> Result<TradeData> {
    let fetch = |name: &str, url: &str| -> Result<Value> {
        let p = cache_file(name);
        let fresh = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|e| e < Duration::from_secs(7 * 86400));
        if fresh {
            if let Ok(v) = std::fs::read_to_string(&p).map_err(anyhow::Error::from).and_then(|t| Ok(serde_json::from_str(&t)?)) {
                return Ok(v);
            }
        }
        let v: Value = agent.get(url).call()?.into_json()?;
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let _ = std::fs::write(&p, v.to_string());
        Ok(v)
    };
    let items = fetch("trade_items.json", &format!("{API}/data/items"))?;
    let stats = fetch("trade_stats.json", &format!("{API}/data/stats"))?;
    Ok(TradeData::from_json(&items, &stats))
}

// ------------------------------------------------------------------ queries
#[derive(Clone, Debug, PartialEq)]
pub struct LookupQuery {
    pub base: String,
    pub rarity: &'static str, // "normal" | "magic"
    pub ilvl_min: Option<i32>,
    pub ilvl_max: Option<i32>,
    pub stats: Vec<(String, Option<f64>)>, // (trade stat id, minimum value)
}

impl LookupQuery {
    pub fn key(&self) -> String {
        let mut s: Vec<String> = self.stats.iter().map(|(i, m)| format!("{i}>={}", m.unwrap_or(0.0))).collect();
        s.sort();
        format!("{}|{}|{:?}-{:?}|{}", self.base, self.rarity, self.ilvl_min, self.ilvl_max, s.join(","))
    }

    pub fn body(&self) -> Value {
        let mut query = json!({"status": {"option": "online"}, "type": self.base});
        if !self.stats.is_empty() {
            let filters: Vec<Value> = self.stats.iter().map(|(id, min)| match min {
                Some(m) => json!({"id": id, "value": {"min": m}}),
                None => json!({"id": id}),
            }).collect();
            query["stats"] = json!([{"type": "and", "filters": filters}]);
        }
        let mut misc = json!({});
        if let Some(a) = self.ilvl_min {
            misc["ilvl"]["min"] = json!(a);
        }
        if let Some(b) = self.ilvl_max {
            misc["ilvl"]["max"] = json!(b);
        }
        query["filters"] = json!({"type_filters": {"filters": {"rarity": {"option": self.rarity}}}});
        if misc.as_object().is_some_and(|m| !m.is_empty()) {
            query["filters"]["misc_filters"] = json!({"filters": misc});
        }
        json!({"query": query, "sort": {"price": "asc"}})
    }
}

/// Statistics + cautions from listing prices (already in exalted orbs).
pub fn summarize(prices_ex: &[f64], total: u32, title: String) -> LookupCard {
    let mut card = LookupCard { title, total, sampled: prices_ex.len() as u32, ..Default::default() };
    if prices_ex.is_empty() {
        card.state = if total == 0 { LookupState::NoListings } else { LookupState::Failed("listings had no usable prices".into()) };
        return card;
    }
    card.state = LookupState::Ready;
    card.low_ex = prices_ex.iter().copied().fold(f64::MAX, f64::min);
    card.high_ex = prices_ex.iter().copied().fold(f64::MIN, f64::max);
    card.avg_ex = prices_ex.iter().sum::<f64>() / prices_ex.len() as f64;
    if total < 5 {
        card.caution.push(format!("thin market ({total} listing{}): price unreliable", if total == 1 { "" } else { "s" }));
    }
    if total >= 150 {
        card.caution.push(format!("crowded ({total} listings): asking prices race to the bottom"));
    }
    if card.low_ex > 0.0 && card.high_ex >= 4.0 * card.low_ex {
        card.caution.push("wide spread: the average is skewed".into());
    }
    card
}

// ------------------------------------------------------------------- client
pub struct TradeClient {
    agent: ureq::Agent,
    last: Mutex<Option<Instant>>,
}

impl TradeClient {
    pub fn new(contact: &str) -> Self {
        let ua = if contact.trim().is_empty() { "LootLens/0.3 (PoE2 price overlay)".to_string() } else { format!("LootLens/0.3 (PoE2 price overlay; {})", contact.trim()) };
        Self { agent: ureq::AgentBuilder::new().user_agent(&ua).timeout(Duration::from_secs(20)).build(), last: Mutex::new(None) }
    }

    pub fn agent(&self) -> &ureq::Agent {
        &self.agent
    }

    fn throttle(&self) {
        let mut last = self.last.lock();
        if let Some(t) = *last {
            let gap = Duration::from_millis(1400);
            if t.elapsed() < gap {
                std::thread::sleep(gap - t.elapsed());
            }
        }
        *last = Some(Instant::now());
    }

    fn call(&self, req: ureq::Request, body: Option<&Value>) -> Result<Value> {
        self.throttle();
        let r = match body {
            Some(b) => req.set("Content-Type", "application/json").send_json(b.clone()),
            None => req.call(),
        };
        match r {
            Ok(resp) => Ok(resp.into_json()?),
            Err(ureq::Error::Status(429, resp)) => {
                let wait = resp.header("Retry-After").and_then(|v| v.parse::<u64>().ok()).unwrap_or(10);
                *self.last.lock() = Some(Instant::now() + Duration::from_secs(wait));
                bail!("trade site rate limit: retry in {wait}s")
            }
            Err(ureq::Error::Status(c, _)) => bail!("trade site answered HTTP {c}"),
            Err(e) => Err(anyhow!("trade site unreachable: {e}")),
        }
    }

    /// Run the search + fetch the cheapest 10 listings. `to_ex` converts (amount, currency tag) to exalted orbs.
    pub fn lookup(&self, league: &str, q: &LookupQuery, title: String, to_ex: &dyn Fn(f64, &str) -> Option<f64>) -> Result<LookupCard> {
        let enc: String = league.bytes().map(|b| if b.is_ascii_alphanumeric() || b == b'-' { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
        let search = self.call(self.agent.post(&format!("{API}/search/poe2/{enc}")), Some(&q.body()))?;
        let total = search["total"].as_u64().unwrap_or(0) as u32;
        let ids: Vec<&str> = search["result"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).take(10).collect();
        if ids.is_empty() {
            return Ok(summarize(&[], 0, title));
        }
        let qid = search["id"].as_str().ok_or_else(|| anyhow!("search returned no id"))?;
        let fetched = self.call(self.agent.get(&format!("{API}/fetch/{}", ids.join(","))).query("query", qid).query("realm", "poe2"), None)?;
        let mut prices = Vec::new();
        let mut skipped = 0;
        for r in fetched["result"].as_array().into_iter().flatten() {
            let p = &r["listing"]["price"];
            match (p["amount"].as_f64(), p["currency"].as_str()) {
                (Some(a), Some(c)) => match to_ex(a, c) {
                    Some(ex) => prices.push(ex),
                    None => skipped += 1,
                },
                _ => skipped += 1,
            }
        }
        let mut card = summarize(&prices, total, title);
        if skipped > 0 && card.state == LookupState::Ready {
            card.caution.push(format!("{skipped} listing(s) in currencies we can't convert were skipped"));
        }
        Ok(card)
    }
}

// ------------------------------------------------------------------- threads
pub struct LookupReq {
    pub key: String,
    pub title: String,
    pub query: LookupQuery,
}

pub struct LookupEntry {
    pub card: LookupCard,
    pub at: Instant,
}

/// Loads the static trade data once, then serves lookup requests one by one.
pub fn lookup_worker(sh: Arc<Shared>, rx: Receiver<LookupReq>) {
    let client = TradeClient::new(&sh.cfg.read().lookup_contact);
    match load_trade_data(client.agent()) {
        Ok(d) => {
            log::info!("trade data: {} base types", d.n_bases());
            *sh.trade.write() = Some(Arc::new(d));
        }
        Err(e) => {
            log::warn!("trade data unavailable ({e}); item lookup off");
            return;
        }
    }
    while let Ok(req) = rx.recv() {
        if sh.stopping() {
            break;
        }
        let rates = sh.prices.rates();
        let to_ex = |amount: f64, cur: &str| sh.prices.currency_divine(cur).map(|d| amount * d * rates.exalted);
        let card = match client.lookup(&sh.prices.league(), &req.query, req.title.clone(), &to_ex) {
            Ok(c) => c,
            Err(e) => {
                log::warn!("lookup failed: {e}");
                LookupCard { title: req.title.clone(), state: LookupState::Failed(e.to_string()), ..Default::default() }
            }
        };
        log::info!("lookup done: {:?} total {} avg {:.2} ex", card.state, card.total, card.avg_ex);
        sh.lookups.lock().insert(req.key, LookupEntry { card, at: Instant::now() });
    }
}

pub fn is_fresh(e: &LookupEntry) -> bool {
    e.at.elapsed() < CACHE_TTL && !matches!(e.card.state, LookupState::Failed(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> TradeData {
        let items = json!({"result": [{"id": "accessory", "entries": [{"type": "Heavy Belt"}, {"type": "Utility Belt"}, {"type": "Gold Ring"},
                                                                       {"type": "Gold Ring", "name": "Andvarius", "text": "Andvarius Gold Ring", "flags": {"unique": true}}]},
                                   {"id": "armour", "entries": [{"type": "Fierce Greathelm"}, {"type": "Heavy"}]}]});
        let stats = json!({"result": [
            {"id": "explicit", "entries": [{"id": "explicit.stat_life", "text": "# to maximum Life", "type": "explicit"},
                                           {"id": "explicit.stat_fire", "text": "#% to Fire Resistance", "type": "explicit"},
                                           {"id": "explicit.stat_dmg", "text": "Adds # to # Physical Damage", "type": "explicit"}]},
            {"id": "implicit", "entries": [{"id": "implicit.stat_life", "text": "# to maximum Life", "type": "implicit"},
                                           {"id": "implicit.stat_charm", "text": "Has # Charm Slots", "type": "implicit"}]},
            {"id": "rune", "entries": [{"id": "rune.stat_x", "text": "# to maximum Life", "type": "rune"}]}]});
        TradeData::from_json(&items, &stats)
    }

    #[test]
    fn templates() {
        assert_eq!(stat_template("+30% to Fire Resistance"), ("#% to fire resistance".into(), vec![30.0]));
        assert_eq!(stat_template("Adds 5 to 10 Physical Damage").1, vec![5.0, 10.0]);
        assert_eq!(stat_template("+60 to maximum Life").0, "# to maximum life");
    }

    #[test]
    fn base_types() {
        let d = data();
        assert_eq!(d.n_bases(), 5); // uniques (with a name) are not base types
        assert_eq!(d.find_base("Sturdy Heavy Belt of the Whale").as_deref(), Some("Heavy Belt"));
        assert_eq!(d.find_base("Heavy Belt").as_deref(), Some("Heavy Belt"));
        assert_eq!(d.find_base("Heavy Be1t of the Whale").as_deref(), Some("Heavy Belt")); // OCR damage
        assert_eq!(d.find_base("Fierce Greathelm").as_deref(), Some("Fierce Greathelm"));
        assert!(d.find_base("Totally Unknown Thing").is_none());
    }

    #[test]
    fn mod_lines() {
        let d = data();
        let (s, nums, score) = d.match_stat("+60 to maximum Life").unwrap();
        assert_eq!((s.id.as_str(), nums.clone()), ("explicit.stat_life", vec![60.0])); // explicit beats implicit/rune
        assert!(score >= 92.0);
        let (s, nums, _) = d.match_stat("+31% to Fire Resistance").unwrap();
        assert_eq!((s.id.as_str(), nums), ("explicit.stat_fire", vec![31.0]));
        assert_eq!(d.match_stat("Adds 5 to 10 Physical Damage").unwrap().1, vec![5.0, 10.0]);
        assert_eq!(d.match_stat("Has 2 Charm Slots").unwrap().0.id, "implicit.stat_charm");
        assert!(d.match_stat("Requires Level 40, 61 Str").is_none());
        assert!(d.match_stat("Item Level: 81").is_none());
    }

    #[test]
    fn query_bodies() {
        let q = LookupQuery { base: "Heavy Belt".into(), rarity: "normal", ilvl_min: Some(80), ilvl_max: Some(82), stats: vec![] };
        let b = q.body();
        assert_eq!(b["query"]["type"], "Heavy Belt");
        assert_eq!(b["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"], "normal");
        assert_eq!(b["query"]["filters"]["misc_filters"]["filters"]["ilvl"], json!({"min": 80, "max": 82}));
        assert!(b["query"].get("stats").is_none());
        assert_eq!(b["sort"]["price"], "asc");
        let q = LookupQuery { base: "Heavy Belt".into(), rarity: "magic", ilvl_min: None, ilvl_max: None,
                              stats: vec![("explicit.stat_life".into(), Some(54.0)), ("explicit.stat_fire".into(), None)] };
        let b = q.body();
        assert_eq!(b["query"]["stats"][0]["filters"][0], json!({"id": "explicit.stat_life", "value": {"min": 54.0}}));
        assert_eq!(b["query"]["stats"][0]["filters"][1], json!({"id": "explicit.stat_fire"}));
        assert!(b["query"]["filters"].get("misc_filters").is_none());
        assert_ne!(q.key(), LookupQuery { rarity: "normal", ..q.clone() }.key());
    }

    #[test]
    fn statistics_and_cautions() {
        let c = summarize(&[1.0, 1.0, 2.0, 3.0, 3.0, 4.0, 5.0, 6.0, 8.0, 9.0], 3341, "Heavy Belt".into());
        assert_eq!(c.state, LookupState::Ready);
        assert_eq!((c.low_ex, c.high_ex), (1.0, 9.0));
        assert!((c.avg_ex - 4.2).abs() < 1e-9);
        assert!(c.caution.iter().any(|w| w.contains("crowded")) && c.caution.iter().any(|w| w.contains("wide spread")));
        let thin = summarize(&[300.0, 350.0], 2, "x".into());
        assert!(thin.caution.iter().any(|w| w.contains("thin market (2 listings)")));
        assert!(!thin.caution.iter().any(|w| w.contains("wide")));
        assert_eq!(summarize(&[], 0, "x".into()).state, LookupState::NoListings);
    }
}
